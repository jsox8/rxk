use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rxk::protocol::{Assurance, BuildState, Code, PathKind, Request, SyncState};
use serde_json::{Value, json};

use crate::builds;
use crate::support::Rig;
use crate::support::agent::Agent;
use crate::support::fixture::{self, write};

const BALANCE: &str = "ReplicatedStorage.RxkDemo.Balance";

async fn agent(rig: &Rig) -> Agent {
    Agent::launch(&rig.home, rig.port()).await
}

async fn bound_to_active_main() -> (Rig, Agent) {
    let rig = Rig::new().await;
    rig.studio.switch(&rig.main_id().await).await.unwrap();
    let agent = agent(&rig).await;
    agent.bind(&rig.fixture.main).await.unwrap();
    (rig, agent)
}

#[tokio::test]
async fn an_agent_only_succeeds_on_code_that_studio_holds() {
    let rig = builds::rig(true).await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    let agent = agent(&rig).await;
    let bound = agent.bind(&rig.fixture.main.join("src")).await.unwrap();
    assert_eq!((bound.id.as_str(), bound.active), (main.as_str(), true));

    write(&rig.fixture.main, "src/Balance.ts", "broken\n");
    let problem = agent.ensure(&["src/Balance.ts"]).await.unwrap_err();
    assert_eq!(problem.code, Code::BuildFailed);
    assert!(problem.message.contains("TS1005"), "{problem}");
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");

    write(&rig.fixture.main, "src/Balance.ts", "return 140\n");
    let fixed = agent.ensure(&["src/Balance.ts"]).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 140\n");
    assert_eq!(fixed.state, Assurance::Verified);
    assert_eq!(fixed.build, BuildState::Succeeded);
    assert_eq!(fixed.worktree_id, main);
    assert_eq!(fixed.workspace, rig.fixture.main.display().to_string());
    assert_eq!(fixed.place_id.as_deref(), Some("0"));
    assert_eq!(fixed.session.as_deref(), Some("studio-1"));
    assert_eq!(fixed.paths, [BALANCE]);
    let status = rig.status().await;
    assert_eq!(fixed.revision, status.revision);
    assert_eq!(fixed.generation, status.generation);
    assert_eq!(fixed.epoch, status.epoch);

    let applied = rig.studio.applied().len();
    let again = agent.ensure(&["src/Balance.ts"]).await.unwrap();
    assert_eq!((again.revision, again.writes), (fixed.revision, 0));
    assert_eq!(again.state, Assurance::Verified);
    assert_eq!(rig.studio.applied().len(), applied);

    let offer = json!({ "checkoutId": combat });
    let preview = agent.call("worktree_preview", offer.clone()).await.unwrap();
    let before = rig.studio.instances();
    let background = self::agent(&rig).await;
    assert!(!background.bind(&rig.fixture.combat).await.unwrap().active);
    write(&rig.fixture.main, "src/Balance.ts", "return 140\n");
    let refused = background.ensure(&["src/Balance.ts"]).await.unwrap_err();
    assert_eq!(refused.code, Code::InactiveWorktree);
    assert_eq!(rig.studio.instances(), before);
    assert_eq!(rig.studio.applied().len(), applied);
    assert_eq!(rig.status().await.active.unwrap().id, main);
    let unchanged = agent.call("worktree_preview", offer).await.unwrap();
    assert_eq!(unchanged, preview);
}

#[tokio::test]
async fn a_save_is_never_missed_even_before_the_watcher_sees_it() {
    let (rig, agent) = bound_to_active_main().await;
    for value in 0..40 {
        let source = format!("return {value}\n");
        write(&rig.fixture.main, "demo/Balance.luau", &source);
        let ensured = agent.ensure(&["demo/Balance.luau"]).await.unwrap();
        assert_eq!(rig.studio.source("Balance").unwrap(), source);
        assert_eq!(ensured.state, Assurance::OutputVerified);
        assert_eq!(ensured.build, BuildState::Unknown);
    }
}

#[tokio::test]
async fn created_deleted_and_renamed_files_are_reported() {
    let (rig, agent) = bound_to_active_main().await;
    let main = &rig.fixture.main;
    write(main, "demo/combat/Crit.luau", "return 2\n");
    fs::remove_file(main.join("demo/Legacy.luau")).unwrap();
    fs::rename(main.join("demo/Shared.luau"), main.join("demo/Shared.lua")).unwrap();
    let absolute = main.join("demo/combat/Crit.luau").display().to_string();
    let paths = [
        absolute.as_str(),
        "demo/Legacy.luau",
        "demo/Shared.luau",
        "demo/Shared.lua",
    ];
    let ensured = agent.ensure(&paths).await.unwrap();
    let kinds: Vec<PathKind> = ensured.results.iter().map(|r| r.kind).collect();
    let (output, removed) = (PathKind::Output, PathKind::Removed);
    assert_eq!(kinds, [output, removed, removed, output]);
    assert!(ensured.results[1].note.is_none());
    assert!(ensured.results[2].note.is_some());
    assert!(rig.studio.source("Legacy").is_none());
    assert_eq!(rig.studio.source("combat/Crit").unwrap(), "return 2\n");

    fs::remove_dir_all(main.join("demo/combat")).unwrap();
    let ensured = agent.ensure(&["demo/combat"]).await.unwrap();
    assert_eq!(ensured.results[0].kind, PathKind::Removed);
    assert!(rig.studio.find("combat").is_none());
}

#[tokio::test]
async fn a_path_that_is_not_synced_is_never_reported_as_verified() {
    let (rig, agent) = bound_to_active_main().await;
    write(&rig.fixture.main, "notes.md", "hello\n");
    write(&rig.fixture.main, "demo/notes.md", "hello\n");
    let elsewhere = rig.fixture.combat.join("demo/Balance.luau");
    for path in ["notes.md", "demo/notes.md", elsewhere.to_str().unwrap()] {
        let problem = agent.ensure(&["demo/Balance.luau", path]).await;
        let problem = problem.unwrap_err();
        assert_eq!(problem.code, Code::NotSynced, "{path}");
        assert_eq!(problem.paths, [path]);
    }
}

#[tokio::test]
async fn an_agent_must_say_where_it_works() {
    let (rig, _) = bound_to_active_main().await;
    let agent = agent(&rig).await;
    let unbound = agent.ensure(&[]).await.unwrap_err();
    assert_eq!(unbound.code, Code::WorktreeNotBound);
    let relative = agent.bind(std::path::Path::new("main")).await.unwrap_err();
    assert_eq!(relative.code, Code::WorktreeNotBound);

    let other = tempfile::tempdir().unwrap();
    let stranger = fixture::create(&other.path().join("repo"));
    let foreign = agent.bind(&stranger.main).await.unwrap_err();
    assert_eq!(foreign.code, Code::Git);
    assert!(
        foreign.message.contains("different repository"),
        "{foreign}"
    );
    assert!(agent.ensure(&[]).await.is_err());
}

#[tokio::test]
async fn a_replaced_worktree_must_be_bound_again() {
    let rig = Rig::new().await;
    let combat = rig.combat_id().await;
    rig.studio.switch(&combat).await.unwrap();
    let agent = agent(&rig).await;
    agent.bind(&rig.fixture.combat).await.unwrap();
    agent.ensure(&[]).await.unwrap();

    let path = rig.fixture.combat.to_str().unwrap();
    fixture::git(&rig.fixture.main, &["worktree", "remove", "--force", path]);
    fixture::git(
        &rig.fixture.main,
        &["worktree", "add", "--quiet", path, "combat"],
    );
    let replaced = agent.ensure(&[]).await.unwrap_err();
    assert_eq!(replaced.code, Code::WorktreeNotBound);
    let rebound = agent.bind(&rig.fixture.combat).await.unwrap();
    assert_ne!(rebound.id, combat);
    let inactive = agent.ensure(&[]).await.unwrap_err();
    assert_eq!(inactive.code, Code::InactiveWorktree);
}

#[tokio::test]
async fn the_same_agent_survives_a_stopped_service() {
    let (mut rig, _) = bound_to_active_main().await;
    let port = rig.port();
    let agent = Agent::launch(&rig.home, port).await;
    agent.bind(&rig.fixture.main).await.unwrap();
    rig.stop().await;
    let status = agent.call("sync_status", json!({})).await.unwrap();
    assert_eq!(status["state"], "not_running");
    let action = status["problem"]["action"].as_str().unwrap();
    assert!(action.contains("rxk dev"), "{action}");
    let problem = agent.ensure(&[]).await.unwrap_err();
    assert_eq!(problem.code, Code::NotRunning);

    write(&rig.fixture.main, "demo/Balance.luau", "return 7\n");
    rig.start_on(port).await;
    let (ensured, ()) = tokio::join!(agent.ensure(&["demo/Balance.luau"]), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        rig.studio.connect(port, "").await.unwrap();
    });
    ensured.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 7\n");
}

#[tokio::test]
async fn waiting_for_studio_is_bounded() {
    let (mut rig, agent) = bound_to_active_main().await;
    rig.studio.disconnect();
    let clock = Instant::now();
    let problem = agent.ensure_within(&[], 700).await.unwrap_err();
    assert_eq!(problem.code, Code::Timeout);
    assert!(problem.message.contains("Studio is not connected"));
    assert!(clock.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn a_developer_who_paused_or_is_playing_stays_in_control() {
    let (mut rig, agent) = bound_to_active_main().await;
    rig.cli(Request::Pause).await.unwrap();
    let snapshots = rig.studio.snapshots();
    let idle = agent.ensure(&["demo/Balance.luau"]).await.unwrap_err();
    assert_eq!(idle.code, Code::Paused);
    assert_eq!(rig.studio.snapshots(), snapshots);
    write(&rig.fixture.main, "demo/Balance.luau", "return 8\n");
    let paused = agent.ensure(&["demo/Balance.luau"]).await.unwrap_err();
    assert_eq!(paused.code, Code::Paused);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    assert!(rig.status().await.paused);

    rig.studio.session.edit = false;
    rig.reconnect().await;
    rig.cli(Request::Resume).await.unwrap();
    let playing = agent.ensure(&["demo/Balance.luau"]).await.unwrap_err();
    assert_eq!(playing.code, Code::Playtest);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

#[tokio::test]
async fn an_edit_made_in_studio_is_a_conflict_and_not_a_success() {
    let (rig, agent) = bound_to_active_main().await;
    rig.studio.edit("Balance", "return 'mine'\n");
    let problem = agent.ensure(&["demo/Balance.luau"]).await.unwrap_err();
    assert_eq!(problem.code, Code::Conflict);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'mine'\n");
    let status = agent.call("sync_status", json!({})).await.unwrap();
    let status = &status["targets"][0];
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["verifiedRevision"], json!(null));
    assert_eq!(status["pendingPaths"], json!([BALANCE]));
}

#[tokio::test]
async fn explain_admits_what_it_cannot_know() {
    let rig = builds::rig(true).await;
    rig.studio.switch(&rig.main_id().await).await.unwrap();
    let agent = agent(&rig).await;
    for directory in [&rig.fixture.main, &rig.fixture.combat] {
        write(directory, "src/Types.ts", "export type A = 1\n");
        write(directory, "src/deep/Other.txt", "x\n");
    }
    agent.bind(&rig.fixture.main).await.unwrap();
    let explain = async |path: &str| {
        let answer = agent.call("sync_explain", json!({ "path": path })).await;
        answer.unwrap()["targets"][0].clone()
    };
    let output = explain("out/Balance.luau").await;
    assert_eq!(
        (&output["kind"], &output["ambiguous"]),
        (&json!("output"), &json!(false))
    );
    assert_eq!(output["instances"], json!([BALANCE]));
    assert_eq!(output["active"], true);

    let source = explain("src/Balance.ts").await;
    assert_eq!(source["kind"], "build_input");
    assert_eq!(source["instances"], json!([BALANCE]));
    assert!(
        source["note"]
            .as_str()
            .unwrap()
            .contains("only the compiler")
    );

    let unknown = explain("src/deep/Other.txt").await;
    assert_eq!(unknown["ambiguous"], true);
    assert_eq!(unknown["instances"], json!([]));

    for path in ["README.md", "../elsewhere.luau", ".git/config"] {
        assert_eq!(explain(path).await["kind"], "not_synced", "{path}");
    }
}

#[tokio::test]
async fn agents_get_no_way_to_switch_or_change_settings() {
    let (rig, agent) = bound_to_active_main().await;
    let mut names: Vec<String> = Vec::new();
    for tool in agent.tools().await {
        names.push(tool.name.to_string());
    }
    names.sort();
    assert_eq!(
        names,
        [
            "sync_ensure",
            "sync_explain",
            "sync_status",
            "worktree_bind",
            "worktree_list",
            "worktree_preview"
        ]
    );
    assert!(agent.instructions().contains("never switches"));
    let list = agent.call("worktree_list", json!({})).await.unwrap();
    assert_eq!(list["targets"][0]["worktrees"].as_array().unwrap().len(), 2);
    assert_eq!(list["boundWorktreeId"], json!(rig.main_id().await));
    let wrong = json!({ "target": "match" });
    let problem = agent.call("sync_status", wrong).await.unwrap_err();
    assert_eq!(problem.code, Code::Config);
    assert_eq!(rig.status().await.state, SyncState::Verified);
}

#[tokio::test]
async fn older_clients_connect_and_stdout_carries_only_the_protocol() {
    let home = tempfile::tempdir().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_rxk"))
        .arg("mcp")
        .env("RXK_HOME", home.path())
        .env("RXK_PORT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "older", "version": "1" }
    }});
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let status = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "sync_status", "arguments": {}
    }});
    let mut output = BufReader::new(server.stdout.take().unwrap()).lines();
    let mut answer = || -> Value {
        let line = output.next().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    writeln!(input, "{hello}").unwrap();
    let welcome = answer();
    assert_eq!(welcome["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(welcome["result"]["serverInfo"]["name"], "rxk");
    writeln!(input, "{ready}\n{status}").unwrap();
    let result = &answer()["result"];
    assert_eq!(result["structuredContent"]["state"], "not_running");
    drop(input);
    assert!(output.next().is_none());
    assert!(server.wait().unwrap().success());
}

#[tokio::test]
async fn a_switch_that_completes_during_the_call_is_not_a_success() {
    let (mut rig, agent) = bound_to_active_main().await;
    let combat = rig.combat_id().await;
    rig.studio
        .fault(|faults| faults.crash_after_ops = Some(usize::MAX));
    let switch = Request::Switch {
        checkout: Some(combat.clone()),
        token: None,
        take_over: false,
    };
    assert!(rig.cli(switch).await.is_err());
    rig.studio.edit("Balance", "return 'mine'\n");
    rig.reconnect().await;
    assert_eq!(rig.blocked().await.code, Code::Interrupted);
    assert_eq!(rig.status().await.active.unwrap().id, rig.main_id().await);

    rig.studio.edit("Balance", "return 250\n");
    let problem = agent.ensure(&["demo/Balance.luau"]).await.unwrap_err();
    assert_eq!(problem.code, Code::InactiveWorktree);
    assert_eq!(rig.status().await.active.unwrap().id, combat);
}
