use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rxk::Problem;
use rxk::cli::Client;
use rxk::daemon::{Daemon, Options};
use rxk::git::Repository;
use rxk::home::Home;
use rxk::protocol::{Code, Explanation, Inbound, PathKind, Preview, Request, Status, SyncState};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::agent::Agent;
use crate::support::fixture::{self, DAMAGE, project, write};
use crate::support::studio::FakeStudio;
use crate::support::{timing, trust};

const COMBAT: &str = "ReplicatedStorage/Combat/Damage";

pub struct Places {
    pub main: PathBuf,
    pub other: PathBuf,
    pub home: Home,
    pub daemon: Daemon,
    pub lobby: FakeStudio,
    pub game: FakeStudio,
    directory: TempDir,
}

async fn daemon(main: &Path, home: &Home) -> Daemon {
    let options = Options {
        port: 0,
        timing: timing(),
        announce: |_| {},
    };
    Daemon::start(main, home.clone(), options).await.unwrap()
}

impl Places {
    pub async fn open(config: &str, prepare: impl Fn(&Path)) -> Places {
        let directory = tempfile::tempdir().unwrap();
        let (main, other) = fixture::places(&directory.path().join("repo"), config);
        prepare(&main);
        prepare(&other);
        let home = Home::at(directory.path().join("home"));
        trust(&home, &main, true).await;
        let daemon = daemon(&main, &home).await;
        let mut lobby = FakeStudio::place("lobby-window", "100001");
        lobby
            .connect(daemon.port, &daemon.pairing_code())
            .await
            .unwrap();
        let mut game = FakeStudio::place("match-window", "100002");
        game.pairing = lobby.pairing.clone();
        game.connect(daemon.port, "").await.unwrap();
        Places {
            main,
            other,
            home,
            daemon,
            lobby,
            game,
            directory,
        }
    }

    async fn new() -> Places {
        let places = Places::open(include_str!("../../examples/workspace.json"), |_| {}).await;
        places.game.claim(None).await.unwrap();
        places
    }

    async fn on_main() -> Places {
        let places = Places::new().await;
        let main = places.id(&places.main).await;
        places.lobby.switch(&main).await.unwrap();
        places.game.switch(&main).await.unwrap();
        places
    }

    pub async fn ask(&self, target: &str, request: Request) -> Result<Value, Problem> {
        let mut client = Client::connect(self.daemon.port, &self.home).await?;
        client.ask(Some(target), &request).await
    }

    pub async fn id(&self, checkout: &Path) -> String {
        let repository = Repository::discover(&self.main).await.unwrap();
        repository.checkout_at(checkout).await.unwrap().id
    }

    pub async fn status(&self, target: &str) -> Status {
        let status = self.ask(target, Request::Status).await.unwrap();
        serde_json::from_value(status).unwrap()
    }

    pub async fn until(&self, target: &str, accept: impl Fn(&Status) -> bool) -> Status {
        for _ in 0..1000 {
            let status = self.status(target).await;
            if accept(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{target} never got there: {:?}", self.status(target).await);
    }

    async fn verified(&self, target: &str) -> Status {
        self.until(target, |status| status.state == SyncState::Verified)
            .await
    }

    async fn holds(&self, target: &str, name: &str, source: &str) {
        let studio = match target {
            "lobby" => &self.lobby,
            _ => &self.game,
        };
        self.until(target, |status| {
            studio.source(name).as_deref() == Some(source) && status.state == SyncState::Verified
        })
        .await;
    }
}

async fn quiet() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

#[tokio::test]
async fn two_places_follow_one_checkout_and_never_another() {
    let mut places = Places::on_main().await;
    let (main, other) = (places.main.clone(), places.other.clone());
    let own = [
        "ServerScriptService/Lobby/Main",
        "ServerScriptService/Match/Main",
    ];
    assert_eq!(places.lobby.source(own[0]).unwrap(), "return 1\n");
    assert!(places.lobby.find(own[1]).is_none());
    assert_eq!(places.game.source(own[1]).unwrap(), "return 1\n");
    assert!(places.game.find(own[0]).is_none());

    let reads = places.daemon.shared.files.reads();
    write(&main, DAMAGE, "return 2\n");
    places.holds("lobby", COMBAT, "return 2\n").await;
    places.holds("match", COMBAT, "return 2\n").await;
    assert_eq!(places.daemon.shared.files.reads() - reads, 1);

    let writes = places.game.applied().len();
    write(&main, "apps/lobby/out/Main.server.luau", "return 2\n");
    places.holds("lobby", own[0], "return 2\n").await;
    quiet().await;
    assert_eq!(places.game.applied().len(), writes);

    places.game.disconnect();
    places
        .until("match", |status| status.state == SyncState::Disconnected)
        .await;
    write(&main, DAMAGE, "return 3\n");
    write(&main, "apps/lobby/out/Main.server.luau", "return 3\n");
    places.holds("lobby", COMBAT, "return 3\n").await;
    places.holds("lobby", own[0], "return 3\n").await;
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 2\n");
    places.game.connect(places.daemon.port, "").await.unwrap();
    places.holds("match", COMBAT, "return 3\n").await;
    assert_eq!(places.game.source(own[1]).unwrap(), "return 1\n");
    assert_eq!(places.game.applied().last().unwrap().1, 1);

    let id = places.id(&other).await;
    places.game.switch(&id).await.unwrap();
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 'other'\n");
    let (lobby, game) = (places.lobby.applied().len(), places.game.applied().len());
    write(&other, DAMAGE, "return 'other 2'\n");
    places.holds("match", COMBAT, "return 'other 2'\n").await;
    write(&main, DAMAGE, "return 4\n");
    places.holds("lobby", COMBAT, "return 4\n").await;
    quiet().await;
    assert_eq!(places.lobby.applied().len(), lobby + 1);
    assert_eq!(places.game.applied().len(), game + 1);
    assert_eq!(places.lobby.source(COMBAT).unwrap(), "return 4\n");
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 'other 2'\n");
    assert_eq!(places.verified("lobby").await.active.unwrap().label, "main");
    assert_eq!(
        places.verified("match").await.active.unwrap().label,
        "other"
    );
}

#[tokio::test]
async fn both_places_recover_after_a_restart() {
    let mut places = Places::on_main().await;
    let before = places.verified("match").await;
    places.lobby.disconnect();
    places.game.disconnect();
    places.daemon.stop().await;
    write(&places.main, DAMAGE, "return 5\n");
    places.daemon = daemon(&places.main, &places.home).await;
    places.lobby.connect(places.daemon.port, "").await.unwrap();
    places.game.connect(places.daemon.port, "").await.unwrap();
    places.holds("lobby", COMBAT, "return 5\n").await;
    places.holds("match", COMBAT, "return 5\n").await;
    assert_eq!(places.verified("match").await.revision, before.revision + 1);
}

#[tokio::test]
async fn a_reopened_place_loses_a_script_that_was_deleted_everywhere() {
    const EXTRA: &str = "apps/lobby/out/Extra.server.luau";
    const INSTANCE: &str = "ServerScriptService/Extra";
    let whole_service = r#"{"name": "lobby", "tree": {"$className": "DataModel",
        "ServerScriptService": {"$path": "out"}}}"#;
    let mut places = Places::open(include_str!("../../examples/workspace.json"), |checkout| {
        write(checkout, "apps/lobby/default.project.json", whole_service);
        write(checkout, EXTRA, "return 'extra'\n");
    })
    .await;
    let main = places.id(&places.main).await;
    places.lobby.switch(&main).await.unwrap();
    let saved = places.lobby.instances();
    let port = places.daemon.port;
    let gone = |status: &Status| status.state == SyncState::Disconnected;

    places.lobby.disconnect();
    places.until("lobby", gone).await;
    fs::remove_file(places.main.join(EXTRA)).unwrap();
    places.lobby.remove(INSTANCE);
    places.lobby.connect(port, "").await.unwrap();
    places.verified("lobby").await;

    places.lobby.reopen("lobby-again", saved);
    places.until("lobby", gone).await;
    assert!(places.lobby.find(INSTANCE).is_some());
    places.lobby.connect(port, "").await.unwrap();
    places.lobby.claim(None).await.unwrap();
    places.verified("lobby").await;
    assert!(places.lobby.find(INSTANCE).is_none());
}

#[tokio::test]
async fn a_window_reaches_only_the_target_of_its_place() {
    let places = Places::on_main().await;
    let mut stranger = FakeStudio::place("stranger", "777");
    stranger.pairing = places.lobby.pairing.clone();
    stranger.connect(places.daemon.port, "").await.unwrap();
    let refused = stranger.claim(Some("lobby")).await.unwrap_err();
    assert_eq!(refused.code, Code::Unbound);
    assert!(refused.message.contains("100001"), "{refused}");
    let names = async |studio: &FakeStudio| -> Vec<String> {
        let choices = studio.choices().await;
        choices.into_iter().map(|target| target.name).collect()
    };
    assert_eq!(names(&stranger).await, ["lobby", "match"]);
    let pause = Request::Pause;
    assert_eq!(
        places.lobby.claim(Some("nope")).await.unwrap_err().code,
        Code::Config
    );
    let foreign = places.lobby.request_for(Some("match"), Request::Pause);
    assert_eq!(foreign.await.unwrap_err().code, Code::Unbound);
    places.lobby.request(pause).await.unwrap();
    assert!(places.status("lobby").await.paused);
    assert!(!places.status("match").await.paused);
    places.lobby.request(Request::Resume).await.unwrap();

    places.game.send(Inbound::Mode {
        edit: true,
        place: "777".into(),
    });
    places
        .until("match", |status| status.state == SyncState::Disconnected)
        .await;
    assert_eq!(names(&places.game).await, ["lobby", "match"]);
    let writes = places.game.applied().len();
    write(&places.main, DAMAGE, "return 6\n");
    places.holds("lobby", COMBAT, "return 6\n").await;
    assert_eq!(places.game.applied().len(), writes);
    places.game.send(Inbound::Mode {
        edit: true,
        place: "100002".into(),
    });
    places.holds("match", COMBAT, "return 6\n").await;
    assert!(stranger.instances().is_empty());
}

#[tokio::test]
async fn unpublished_places_choose_their_target_and_keep_it() {
    let config = include_str!("../../examples/workspace.json");
    let config = config
        .replace("      \"placeId\": \"100001\",\n", "")
        .replace("      \"placeId\": \"100002\",\n", "");
    let mut places = Places::open(&config, |_| {}).await;
    assert_eq!(places.game.choices().await.len(), 2);
    let unchosen = places.game.request(Request::Status).await.unwrap_err();
    assert_eq!(unchosen.code, Code::Unbound);
    places.game.claim(Some("match")).await.unwrap();
    places.lobby.claim(Some("lobby")).await.unwrap();
    let main = places.id(&places.main).await;
    places.game.switch(&main).await.unwrap();
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 1\n");
    assert!(places.lobby.instances().is_empty());

    places.game.disconnect();
    write(&places.main, DAMAGE, "return 7\n");
    places.game.connect(places.daemon.port, "").await.unwrap();
    places.holds("match", COMBAT, "return 7\n").await;
}

const BUILD: &str = r#"set -e
echo "$PWD" >> "$(git rev-parse --show-toplevel)/../builds.log"
mkdir -p out
for file in src/*.ts; do cp "$file" "out/$(basename "$file" .ts).luau"; done
"#;

#[tokio::test]
async fn a_shared_package_is_built_once_for_both_places() {
    let build = r#""build": { "command": ["sh", "build.sh"], "inputs": ["src"] }"#;
    let config = include_str!("../../examples/workspace.json")
        .replace(
            r#""output": "out""#,
            &format!(r#""output": "out", {build}"#),
        )
        .replace(
            r#""dependsOn": ["combat"]"#,
            &format!(r#""dependsOn": ["combat"], {build}"#),
        );
    let places = Places::open(&config, |checkout| {
        for dir in ["packages/combat", "apps/lobby", "apps/match"] {
            let _ = fs::remove_dir_all(checkout.join(dir).join("out"));
            write(checkout, &format!("{dir}/build.sh"), BUILD);
            write(checkout, &format!("{dir}/src/Main.ts"), "return 1\n");
        }
        write(checkout, "packages/combat/src/Damage.ts", "return 1\n");
    })
    .await;
    let builds = || -> Vec<String> {
        let log = fs::read_to_string(places.main.join("../builds.log")).unwrap_or_default();
        log.lines()
            .map(|line| line.rsplit('/').next().unwrap().to_string())
            .collect()
    };
    places.game.claim(None).await.unwrap();
    let main = places.id(&places.main).await;
    let (lobby, game) = tokio::join!(places.lobby.switch(&main), places.game.switch(&main));
    lobby.unwrap();
    game.unwrap();
    let mut first = builds();
    first.sort();
    assert_eq!(first, ["combat", "lobby", "match"]);

    write(&places.main, "packages/combat/src/Damage.ts", "return 2\n");
    places.holds("lobby", COMBAT, "return 2\n").await;
    places.holds("match", COMBAT, "return 2\n").await;
    let combat = builds().iter().filter(|name| *name == "combat").count();
    assert_eq!(combat, 2);

    let agent = Agent::launch(&places.home, places.daemon.port).await;
    agent.bind(&places.main).await.unwrap();
    let paths = ["packages/combat/src/Damage.ts"];
    let ensured = agent.ensure_in("match", &paths, 20_000).await.unwrap();
    assert_eq!(ensured.paths, ["ReplicatedStorage.Combat.Damage"]);
    assert_eq!(serde_json::to_value(ensured.state).unwrap(), "verified");

    let file = "apps/lobby/default.project.json";
    let misspelt = project("Lobby").replace("$path\": \"out", "$path\": \"gone");
    write(&places.main, file, &misspelt);
    let missing = places.until("lobby", |s| s.problem.is_some()).await;
    assert_eq!(missing.problem.unwrap().code, Code::OutputMissing);
    write(&places.main, file, &project("Lobby"));
    places.verified("lobby").await;
}

#[tokio::test]
async fn project_changes_are_followed_and_mistakes_change_nothing() {
    let places = Places::on_main().await;
    let file = "apps/lobby/default.project.json";
    let before = places.lobby.instances();
    let text = project("Lobby");

    write(
        &places.main,
        file,
        &text.replace("$path\": \"out", "$path\": \"gone"),
    );
    let missing = places.until("lobby", |s| s.problem.is_some()).await;
    let problem = missing.problem.unwrap();
    assert_eq!(problem.code, Code::OutputMissing);
    assert_eq!(problem.paths, ["apps/lobby/gone"]);
    assert_eq!(places.lobby.instances(), before);

    let model = r#""Lobby": { "$className": "Model", "Inner": { "$path": "out" } } "#;
    let unsupported = text.replace(r#""Lobby": { "$path": "out" }"#, model);
    write(&places.main, file, &unsupported);
    let blocked = |s: &Status| matches!(&s.problem, Some(p) if p.code == Code::Unsupported);
    let problem = places.until("lobby", blocked).await.problem.unwrap();
    assert!(problem.message.contains("Model"), "{problem}");
    assert_eq!(places.lobby.instances(), before);

    write(
        &places.main,
        file,
        &text.replace("\"Combat\"", "\"Fighting\""),
    );
    places
        .holds("lobby", "ReplicatedStorage/Fighting/Damage", "return 1\n")
        .await;
    assert!(places.lobby.find("ReplicatedStorage/Combat").is_none());
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 1\n");
}

#[tokio::test]
async fn a_package_mapped_elsewhere_than_it_was_compiled_for_is_refused() {
    let places = Places::on_main().await;
    let source =
        r#"local d = TS.import(script, game:GetService("ReplicatedStorage"), "Combat", "Damage")"#;
    write(&places.main, "packages/combat/out/Extra.luau", source);
    places
        .holds("lobby", "ReplicatedStorage/Combat/Extra", source)
        .await;
    places
        .holds("match", "ReplicatedStorage/Combat/Extra", source)
        .await;
    let moved = project("Match").replace("\"Combat\"", "\"Fighting\"");
    write(&places.main, "apps/match/default.project.json", &moved);
    let refused = places.until("match", |s| s.problem.is_some()).await;
    let problem = refused.problem.unwrap();
    assert_eq!(problem.code, Code::ImportUnmapped);
    assert_eq!(problem.paths, ["packages/combat/out/Extra.luau"]);
    assert!(places.game.find("ReplicatedStorage/Fighting").is_none());
    assert_eq!(places.verified("lobby").await.problem, None);
}

#[tokio::test]
async fn an_emptied_output_never_wipes_what_it_filled() {
    let places = Places::on_main().await;
    let before = places.game.instances();
    fs::remove_file(places.main.join("apps/match/out/Main.server.luau")).unwrap();
    let blocked = places.until("match", |s| s.problem.is_some()).await;
    assert_eq!(blocked.problem.unwrap().code, Code::OutputMissing);
    assert_eq!(places.game.instances(), before);
    fs::remove_dir_all(places.main.join("packages/combat/out")).unwrap();
    quiet().await;
    assert_eq!(places.game.instances(), before);
    assert!(places.lobby.source(COMBAT).is_some());
    write(&places.main, DAMAGE, "return 8\n");
    write(
        &places.main,
        "apps/match/out/Main.server.luau",
        "return 8\n",
    );
    places.holds("match", COMBAT, "return 8\n").await;
    places.holds("lobby", COMBAT, "return 8\n").await;
}

#[tokio::test]
async fn a_preview_lists_class_changes_and_what_is_left_out() {
    let places = Places::on_main().await;
    let init = "apps/match/out/init.server.luau";
    write(&places.other, init, "return 0\n");
    let noted = project("Match").replace(
        "\"ServerScriptService\"",
        "\"HttpService\": { \"$properties\": { \"HttpEnabled\": true } }, \"ServerScriptService\"",
    );
    write(&places.other, "apps/match/default.project.json", &noted);
    let checkout = Some(places.id(&places.other).await);
    let preview = places.game.request(Request::Preview { checkout }).await;
    let preview: Preview = serde_json::from_value(preview.unwrap()).unwrap();
    assert_eq!((preview.replace, preview.update, preview.remove), (1, 1, 0));
    assert_eq!(preview.notices, ["Not synced: properties of HttpService"]);
}

async fn rxk(places: &Places, arguments: &[&str]) -> (bool, String) {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_rxk"))
        .args(arguments)
        .current_dir(&places.main)
        .env("RXK_HOME", places.home.path())
        .env("RXK_PORT", places.daemon.port.to_string())
        .output()
        .await
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    (output.status.success(), String::from_utf8(text).unwrap())
}

#[tokio::test]
async fn commands_and_agents_name_a_target_when_there_are_several() {
    let places = Places::on_main().await;
    let id = places.id(&places.other).await;
    let (ok, text) = rxk(&places, &["switch", &id]).await;
    assert!(!ok && text.contains("lobby, match"), "{text}");
    let (ok, text) = rxk(&places, &["switch", &id, "--target", "match"]).await;
    assert!(ok, "{text}");
    assert_eq!(places.lobby.source(COMBAT).unwrap(), "return 1\n");
    assert_eq!(places.game.source(COMBAT).unwrap(), "return 'other'\n");

    let (ok, text) = rxk(&places, &["status", "--json"]).await;
    let statuses: Vec<Status> = serde_json::from_str(&text).unwrap();
    assert!(ok);
    let labels = statuses
        .iter()
        .map(|s| s.active.as_ref().unwrap().label.as_str());
    assert_eq!(labels.collect::<Vec<_>>(), ["main", "other"]);
    let (ok, text) = rxk(&places, &["explain", DAMAGE]).await;
    assert!(ok, "{text}");
    for part in [
        "lobby:",
        "match:",
        "package   combat",
        "100002",
        "ReplicatedStorage.Combat.Damage",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(text.contains("Studio shows another checkout"), "{text}");

    let agent = Agent::launch(&places.home, places.daemon.port).await;
    agent.bind(&places.main).await.unwrap();
    let unnamed = agent.call("sync_ensure", json!({ "paths": [] })).await;
    assert_eq!(unnamed.unwrap_err().code, Code::Config);
    agent.ensure_in("lobby", &[DAMAGE], 20_000).await.unwrap();
    let refused = agent.ensure_in("match", &[DAMAGE], 20_000).await;
    assert_eq!(refused.unwrap_err().code, Code::InactiveWorktree);
    let answer = agent.call(
        "sync_explain",
        json!({ "path": "apps/lobby/out/Main.server.luau" }),
    );
    let answer = answer.await.unwrap();
    let explained: Vec<Explanation> = serde_json::from_value(answer["targets"].clone()).unwrap();
    assert_eq!(explained[0].trace.kind, PathKind::Output);
    assert_eq!(explained[1].trace.kind, PathKind::NotSynced);
    drop(agent);
    drop(places.directory);
}
