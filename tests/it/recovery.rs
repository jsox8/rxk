use std::fs;

use rxk::protocol::{Code, Request, SyncState};

use crate::support::Rig;
use crate::support::fixture::write;

async fn on_main() -> (Rig, String, String) {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    (rig, main, combat)
}

async fn interrupt(rig: &mut Rig, destination: &str, after_ops: usize) {
    rig.studio
        .fault(|faults| faults.crash_after_ops = Some(after_ops));
    let answer = rig.studio.begin(Request::Switch {
        checkout: Some(destination.into()),
        token: None,
        take_over: false,
    });
    assert!(answer.await.is_err());
    rig.until("the disconnect", |s| s.state == SyncState::Disconnected)
        .await;
}

#[tokio::test]
async fn a_lost_reply_after_a_full_apply_is_finalised() {
    let (mut rig, main, combat) = on_main().await;
    interrupt(&mut rig, &combat, usize::MAX).await;
    assert_eq!(rig.status().await.active.unwrap().id, main);

    rig.reconnect().await;
    let status = rig.settled().await;
    assert_eq!(status.state, SyncState::Verified);
    assert_eq!(status.active.unwrap().id, combat);
    assert_eq!(status.previous.unwrap().id, main);
}

#[tokio::test]
async fn a_crash_before_any_write_resumes_the_original() {
    let (mut rig, main, combat) = on_main().await;
    let before = rig.studio.instances();
    interrupt(&mut rig, &combat, 0).await;
    rig.reconnect().await;
    let status = rig.settled().await;
    assert_eq!(status.state, SyncState::Verified);
    assert_eq!(status.active.unwrap().id, main);
    assert_eq!(rig.studio.instances(), before);
}

#[tokio::test]
async fn a_half_applied_switch_stays_blocked_until_retry_restores_it() {
    let (mut rig, main, combat) = on_main().await;
    interrupt(&mut rig, &combat, 1).await;
    let mixed = rig.studio.instances();

    rig.stop().await;
    rig.start().await;
    rig.reconnect().await;
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::Interrupted);
    assert_eq!(rig.status().await.active.unwrap().id, main);
    write(&rig.fixture.main, "demo/Shared.luau", "return 9\n");
    rig.quiet().await;
    assert_eq!(rig.studio.instances(), mixed);
    let refused = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(refused.code, Code::Interrupted);

    rig.studio.request(Request::Retry).await.unwrap();
    assert_eq!(rig.studio.names(), ["Balance", "Legacy", "Shared"]);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    assert_eq!(rig.studio.source("Shared").unwrap(), "return 9\n");
    rig.studio.switch(&combat).await.unwrap();
}

#[tokio::test]
async fn an_edit_made_during_an_interruption_is_preserved() {
    let (mut rig, main, combat) = on_main().await;
    interrupt(&mut rig, &combat, usize::MAX).await;
    rig.studio.edit("Balance", "return 'by hand'\n");
    rig.reconnect().await;
    assert_eq!(rig.blocked().await.code, Code::Interrupted);
    let error = rig.studio.request(Request::Retry).await.unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'by hand'\n");
    assert_eq!(rig.status().await.active.unwrap().id, main);
}

#[tokio::test]
async fn a_timeout_is_never_reported_as_success() {
    let (mut rig, main, combat) = on_main().await;
    rig.studio.fault(|faults| faults.ignore_apply = true);
    let mut client = rxk::cli::Client::connect(rig.port(), &rig.home)
        .await
        .unwrap();
    let error = client
        .ask(
            None,
            &Request::Switch {
                checkout: Some(combat.clone()),
                token: None,
                take_over: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Timeout);
    assert_eq!(rig.status().await.active.unwrap().id, main);

    rig.studio.fault(|faults| faults.ignore_apply = false);
    rig.reconnect().await;
    assert_eq!(rig.settled().await.active.unwrap().id, main);
    rig.studio.switch(&combat).await.unwrap();
}

#[tokio::test]
async fn a_success_reply_with_wrong_content_is_rejected() {
    let (rig, main, combat) = on_main().await;
    rig.studio.fault(|faults| {
        faults.edit_during_apply = Some(("Balance".into(), "return 'raced'\n".into()));
    });
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.code, Code::StudioFailed);
    assert_eq!(error.paths, ["ReplicatedStorage.RxkDemo.Balance"]);
    assert_eq!(rig.blocked().await.code, Code::Interrupted);
    assert_eq!(rig.status().await.active.unwrap().id, main);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'raced'\n");
}

#[tokio::test]
async fn pause_and_playtests_hold_writes_and_survive_reconnects() {
    let (mut rig, _, combat) = on_main().await;
    rig.studio.request(Request::Pause).await.unwrap();
    write(&rig.fixture.main, "demo/Balance.luau", "return 1\n");
    rig.stop().await;
    rig.start().await;
    rig.reconnect().await;
    rig.until("paused", |s| s.state == SyncState::Paused).await;
    rig.quiet().await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    let refused = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(refused.code, Code::Paused);
    rig.studio.request(Request::Resume).await.unwrap();
    rig.until_source("Balance", "return 1\n").await;

    let mode = |edit| rxk::protocol::Inbound::Mode {
        edit,
        place: "0".into(),
    };
    rig.studio.send(mode(false));
    rig.until("playtest", |s| s.state == SyncState::Playtest)
        .await;
    write(&rig.fixture.main, "demo/Balance.luau", "return 2\n");
    rig.quiet().await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 1\n");
    let refused = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(refused.code, Code::Playtest);
    rig.studio.send(mode(true));
    rig.until_source("Balance", "return 2\n").await;
}

#[tokio::test]
async fn a_changed_place_needs_a_new_choice() {
    let (rig, main, _) = on_main().await;
    rig.studio.send(rxk::protocol::Inbound::Mode {
        edit: true,
        place: "42".into(),
    });
    rig.until("unbound", |s| s.state == SyncState::Unbound)
        .await;
    write(&rig.fixture.main, "demo/Balance.luau", "return 3\n");
    rig.quiet().await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    rig.studio.request(Request::Claim).await.unwrap();
    rig.until_source("Balance", "return 3\n").await;
    assert_eq!(rig.status().await.active.unwrap().id, main);
}

#[tokio::test]
async fn a_removed_active_checkout_leaves_studio_alone() {
    let (rig, main, combat) = on_main().await;
    rig.studio.switch(&combat).await.unwrap();
    let before = rig.studio.instances();
    let path = rig.fixture.combat.to_str().unwrap();
    crate::support::fixture::git(&rig.fixture.main, &["worktree", "remove", "--force", path]);
    assert!(!rig.fixture.combat.exists());
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::CheckoutMissing);
    rig.quiet().await;
    assert_eq!(rig.studio.instances(), before);
    assert_eq!(rig.status().await.active.unwrap().id, combat);

    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

fn undo_in_studio(rig: &Rig) {
    rig.studio.remove("Crit");
    rig.studio
        .put("Legacy", "ModuleScript", Some("return \"legacy\"\n"));
    rig.studio.send(rxk::protocol::Inbound::Changed);
}

#[tokio::test]
async fn an_undone_switch_blocks_until_it_is_redone() {
    let (rig, main, combat) = on_main().await;
    rig.studio.switch(&combat).await.unwrap();
    let writes = rig.studio.applied().len();
    undo_in_studio(&rig);
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::Conflict);
    assert_eq!(problem.paths, ["ReplicatedStorage.RxkDemo.Legacy"]);
    assert_eq!(rig.studio.applied().len(), writes);

    rig.studio.remove("Legacy");
    rig.studio
        .put("Crit", "ModuleScript", Some("return \"crit\"\n"));
    rig.studio.send(rxk::protocol::Inbound::Changed);
    rig.until("the redo", |s| s.state == SyncState::Verified)
        .await;
    assert_eq!(rig.studio.applied().len(), writes);
    rig.studio.switch(&main).await.unwrap();
}

#[tokio::test]
async fn a_script_that_undo_brought_back_still_belongs_to_rxk() {
    let (mut rig, main, combat) = on_main().await;
    rig.studio.switch(&combat).await.unwrap();
    undo_in_studio(&rig);
    rig.blocked().await;
    rig.stop().await;
    rig.start().await;
    rig.reconnect().await;
    assert_eq!(rig.blocked().await.code, Code::Conflict);

    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    write(&rig.fixture.main, "demo/Legacy.luau", "return 'new'\n");
    rig.until_source("Legacy", "return 'new'\n").await;
    rig.studio.switch(&combat).await.unwrap();
    assert!(rig.studio.find("Legacy").is_none());
}

#[tokio::test]
async fn a_place_reopened_without_saving_catches_up() {
    let (mut rig, main, combat) = on_main().await;
    let saved = rig.studio.instances();
    for text in ["return 7\n", "return 8\n"] {
        write(&rig.fixture.main, "demo/Balance.luau", text);
        rig.until_source("Balance", text).await;
    }
    rig.studio.switch(&combat).await.unwrap();
    write(&rig.fixture.combat, "demo/Balance.luau", "return 9\n");
    rig.until_source("Balance", "return 9\n").await;
    let current = rig.studio.names();

    rig.studio.reopen("studio-2", saved.clone());
    rig.reconnect().await;
    rig.studio.claim(None).await.unwrap();
    assert_eq!(rig.settled().await.state, SyncState::Verified);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 9\n");
    assert_eq!(rig.studio.names(), current);
    assert!(rig.studio.find("Legacy").is_none());

    undo_in_studio(&rig);
    assert_eq!(rig.blocked().await.code, Code::Conflict);
    rig.studio.switch(&main).await.unwrap();
    rig.studio.edit("Balance", "return 7\n");
    rig.studio.send(rxk::protocol::Inbound::Changed);
    assert_eq!(rig.blocked().await.code, Code::Conflict);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 7\n");
}

#[tokio::test]
async fn an_edit_in_a_reopened_place_still_blocks() {
    let (mut rig, _, _) = on_main().await;
    let saved = rig.studio.instances();
    write(&rig.fixture.main, "demo/Balance.luau", "return 7\n");
    rig.until_source("Balance", "return 7\n").await;

    rig.studio.reopen("studio-2", saved.clone());
    rig.studio.edit("Balance", "return 'by hand'\n");
    rig.reconnect().await;
    rig.studio.claim(None).await.unwrap();
    let problem = rig.blocked().await;
    assert_eq!(problem.paths, ["ReplicatedStorage.RxkDemo.Balance"]);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'by hand'\n");

    rig.stop().await;
    rig.studio.reopen("studio-2", saved);
    rig.start().await;
    rig.reconnect().await;
    rig.until_source("Balance", "return 7\n").await;
    assert_eq!(rig.settled().await.state, SyncState::Verified);
}

#[tokio::test]
async fn a_new_script_where_rxk_removed_one_is_left_alone() {
    let (rig, _, combat) = on_main().await;
    rig.studio.switch(&combat).await.unwrap();
    rig.studio
        .put("Legacy", "ModuleScript", Some("return 'by hand'\n"));
    rig.studio.request(Request::Retry).await.unwrap();
    assert_eq!(rig.status().await.state, SyncState::Verified);
    assert_eq!(rig.studio.source("Legacy").unwrap(), "return 'by hand'\n");
}

#[tokio::test]
async fn an_interrupted_live_edit_catches_up_after_another_change() {
    let (mut rig, _, _) = on_main().await;
    rig.studio
        .fault(|faults| faults.crash_after_ops = Some(usize::MAX));
    write(&rig.fixture.main, "demo/Balance.luau", "return 101\n");
    rig.until("the disconnect", |s| s.state == SyncState::Disconnected)
        .await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 101\n");
    write(&rig.fixture.main, "demo/Balance.luau", "return 102\n");
    rig.reconnect().await;
    rig.until_source("Balance", "return 102\n").await;
    assert_eq!(rig.status().await.state, SyncState::Verified);
}

#[tokio::test]
async fn an_unreadable_state_file_stops_startup() {
    let (mut rig, _, _) = on_main().await;
    rig.stop().await;
    let repository = rxk::git::Repository::discover(&rig.fixture.main)
        .await
        .unwrap();
    let file = rig.home.state_file(&repository.key(), "demo");
    fs::write(&file, "{}").unwrap();
    let options = rxk::daemon::Options {
        port: 0,
        timing: rig.timing,
        announce: |_| {},
    };
    let started = rxk::daemon::Daemon::start(&rig.fixture.main, rig.home.clone(), options).await;
    assert_eq!(started.err().unwrap().code, Code::Storage);
}
