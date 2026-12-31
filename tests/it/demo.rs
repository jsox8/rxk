use std::fs;

use rxk::protocol::{Code, OpKind, Preview, Request, SyncState, Window};

use crate::support::Rig;
use crate::support::fixture::write;

async fn preview(rig: &Rig, id: &str) -> Preview {
    let request = Request::Preview {
        checkout: Some(id.into()),
    };
    serde_json::from_value(rig.studio.request(request).await.unwrap()).unwrap()
}

#[tokio::test]
async fn the_five_step_demo_passes() {
    let mut rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);

    rig.studio.switch(&main).await.unwrap();
    assert_eq!(rig.studio.names(), ["Balance", "Legacy", "Shared"]);
    rig.studio.put("DesignerNote", "StringValue", None);
    let note = rig.studio.find("DesignerNote").unwrap();
    let shared = rig.studio.find("Shared").unwrap();

    let plan = preview(&rig, &combat).await;
    assert_eq!(
        (plan.create, plan.update, plan.remove, plan.unchanged),
        (1, 1, 1, 1)
    );
    assert_eq!(rig.status().await.active.unwrap().id, main);
    let switch = Request::Switch {
        checkout: Some(combat.clone()),
        token: Some(plan.token),
        take_over: false,
    };
    rig.studio.request(switch).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 250\n");
    assert_eq!(
        rig.studio.names(),
        ["Balance", "Crit", "DesignerNote", "Shared"]
    );
    assert_eq!(rig.studio.find("Shared").unwrap(), shared);

    write(&rig.fixture.main, "demo/Balance.luau", "return 110\n");
    rig.quiet().await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 250\n");
    let previous = Request::Switch {
        checkout: None,
        token: None,
        take_over: false,
    };
    rig.studio.request(previous.clone()).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 110\n");
    assert_eq!(
        rig.studio.names(),
        ["Balance", "DesignerNote", "Legacy", "Shared"]
    );
    assert_eq!(rig.studio.find("DesignerNote").unwrap(), note);

    rig.studio.switch(&combat).await.unwrap();
    rig.stop().await;
    write(&rig.fixture.combat, "demo/Balance.luau", "return 275\n");
    rig.start().await;
    rig.reconnect().await;
    let status = rig.settled().await;
    assert_eq!(status.state, SyncState::Verified);
    assert_eq!(status.active.unwrap().id, combat);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 275\n");
    write(&rig.fixture.main, "demo/Balance.luau", "return 120\n");
    rig.quiet().await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 275\n");

    rig.cli(previous.clone()).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 120\n");
    rig.cli(previous).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 275\n");
    let status = rig.status().await;
    assert_eq!(rig.studio.status().unwrap().revision, status.revision);
    assert_eq!(rig.studio.status().unwrap().active, status.active);
    assert!(rig.studio.is_connected());
}

#[tokio::test]
async fn an_outdated_preview_is_refreshed_before_anything_is_written() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    let plan = preview(&rig, &combat).await;
    write(&rig.fixture.combat, "demo/Late.luau", "return 1\n");

    let writes = rig.studio.applied().len();
    let switch = |token: String| Request::Switch {
        checkout: Some(combat.clone()),
        token: Some(token),
        take_over: false,
    };
    let error = rig.studio.request(switch(plan.token)).await.unwrap_err();
    assert_eq!(error.code, Code::PreviewOutdated);
    assert_eq!(rig.studio.applied().len(), writes);
    let refreshed = error.preview.unwrap();
    assert_eq!(refreshed.create, 2);
    let status = rig.status().await;
    assert_eq!(status.active.unwrap().id, main);
    assert_eq!(status.state, SyncState::Verified);

    rig.studio.request(switch(refreshed.token)).await.unwrap();
    assert!(rig.studio.find("Late").is_some());
}

#[tokio::test]
async fn studio_edits_unknown_children_and_duplicates_block_a_switch() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();

    rig.studio.edit("Balance", "return 'mine'\n");
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(error.paths, ["ReplicatedStorage.RxkDemo.Balance"]);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'mine'\n");
    rig.studio.edit("Balance", "return 100\n");

    rig.studio.put("Crit", "ModuleScript", Some("designer"));
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.paths, ["ReplicatedStorage.RxkDemo.Crit"]);
    assert_eq!(rig.studio.source("Crit").unwrap(), "designer");
    rig.studio.remove("Crit");

    rig.studio.put("Shared", "ModuleScript", Some("copy"));
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.paths, ["ReplicatedStorage.RxkDemo.Shared"]);

    rig.studio.remove("Shared");
    rig.studio.put("Legacy/Note", "StringValue", None);
    let error = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(error.paths, ["ReplicatedStorage.RxkDemo.Legacy.Note"]);
    let status = rig.status().await;
    assert_eq!(status.active.unwrap().id, main);
    assert_eq!(rig.studio.applied().len(), 1);
    assert!(rig.studio.status().unwrap().last_failure.is_some());

    rig.studio.remove("Legacy/Note");
    rig.studio.switch(&combat).await.unwrap();
}

#[tokio::test]
async fn an_edit_between_checking_and_applying_is_never_overwritten() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();

    let (release, hold) = tokio::sync::oneshot::channel();
    rig.studio.fault(|faults| faults.hold_apply = Some(hold));
    let answer = rig.studio.begin(Request::Switch {
        checkout: Some(combat.clone()),
        token: None,
        take_over: false,
    });
    rig.until("applying", |s| {
        s.step == Some(rxk::protocol::Step::Applying)
    })
    .await;
    rig.studio.edit("Legacy", "return 'edited'\n");
    release.send(()).unwrap();
    let error = answer.await.unwrap().unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(rig.studio.source("Legacy").unwrap(), "return 'edited'\n");
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
    assert_eq!(rig.settled().await.active.unwrap().id, main);
}

#[tokio::test]
async fn only_the_winning_switch_changes_state() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    rig.studio.fault(|faults| faults.stale_replies = true);

    let (release, hold) = tokio::sync::oneshot::channel();
    rig.studio.fault(|faults| faults.hold_apply = Some(hold));
    let first = rig.studio.begin(Request::Switch {
        checkout: Some(combat.clone()),
        token: None,
        take_over: false,
    });
    rig.until("switching", |s| s.state == SyncState::Switching)
        .await;
    let competing = Request::Switch {
        checkout: Some(main.clone()),
        token: None,
        take_over: false,
    };
    assert_eq!(rig.cli(competing).await.unwrap_err().code, Code::Busy);
    release.send(()).unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(rig.status().await.active.unwrap().id, combat);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 250\n");
}

#[tokio::test]
async fn switching_between_identical_checkouts_still_transfers_ownership() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    for name in ["Balance", "Shared", "Legacy"] {
        let from = rig.fixture.main.join(format!("demo/{name}.luau"));
        let to = rig.fixture.combat.join(format!("demo/{name}.luau"));
        fs::copy(from, to).unwrap();
    }
    fs::remove_file(rig.fixture.combat.join("demo/Crit.luau")).unwrap();
    rig.studio.switch(&main).await.unwrap();
    let before = rig.status().await;
    let instances = rig.studio.instances();

    rig.studio.switch(&combat).await.unwrap();
    let after = rig.status().await;
    assert_eq!(after.active.unwrap().id, combat);
    assert_eq!(after.previous.unwrap().id, main);
    assert_eq!(after.writes, 0);
    assert!(after.generation > before.generation && after.revision > before.revision);
    assert_eq!(rig.studio.instances(), instances);
    assert_eq!(rig.studio.applied().last().unwrap().1, 0);

    write(&rig.fixture.main, "demo/Balance.luau", "return 1\n");
    write(&rig.fixture.combat, "demo/Shared.luau", "return 2\n");
    rig.until_source("Shared", "return 2\n").await;
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

#[tokio::test]
async fn a_second_window_is_never_written_without_a_choice() {
    let mut rig = Rig::new().await;
    let main = rig.main_id().await;
    rig.studio.switch(&main).await.unwrap();

    let mut second = crate::support::studio::FakeStudio::new("studio-2");
    second.pairing.clone_from(&rig.studio.pairing);
    second.connect(rig.port(), "").await.unwrap();
    rig.studio.disconnect();
    rig.until("the other window", |s| s.state == SyncState::Unbound)
        .await;
    write(&rig.fixture.main, "demo/Balance.luau", "return 5\n");
    rig.quiet().await;
    assert!(second.instances().is_empty());
    assert_eq!(second.window(), Some(Window::Available));
    assert_eq!(
        second.switch(&main).await.unwrap_err().code,
        Code::Disconnected
    );

    second.request(Request::Claim).await.unwrap();
    rig.settled().await;
    assert_eq!(second.source("Balance").unwrap(), "return 5\n");

    rig.reconnect().await;
    write(&rig.fixture.main, "demo/Balance.luau", "return 6\n");
    rig.quiet().await;
    assert_eq!(second.source("Balance").unwrap(), "return 6\n");
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 100\n");
}

#[tokio::test]
async fn preview_lists_what_will_happen() {
    let rig = Rig::new().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    rig.studio.switch(&main).await.unwrap();
    let plan = preview(&rig, &combat).await;
    let listed: Vec<_> = plan.changes.iter().map(|c| (c.kind, &c.path[..])).collect();
    assert_eq!(
        listed,
        [
            (OpKind::Update, "ReplicatedStorage.RxkDemo.Balance"),
            (OpKind::Create, "ReplicatedStorage.RxkDemo.Crit"),
            (OpKind::Remove, "ReplicatedStorage.RxkDemo.Legacy"),
        ]
    );
    assert_eq!(plan.from.unwrap().label, "main");
    assert_eq!(plan.to.label, "combat");
}
