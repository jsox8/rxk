use rxk::protocol::{Code, Preview, Request, SyncState};
use serde_json::Value;

use crate::support::Rig;
use crate::support::fixture::write;

async fn filled_like_main() -> (Rig, String, String) {
    let rig = Rig::new().await;
    for (name, source) in [
        ("Balance", "return 100\n"),
        ("Legacy", "return \"legacy\"\n"),
        ("Shared", "return \"same\"\n"),
    ] {
        rig.studio.put(name, "ModuleScript", Some(source));
    }
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);
    (rig, main, combat)
}

async fn preview(rig: &Rig, id: &str) -> Preview {
    let request = Request::Preview {
        checkout: Some(id.into()),
    };
    serde_json::from_value(rig.studio.request(request).await.unwrap()).unwrap()
}

fn take_over(id: &str, token: Option<String>) -> Request {
    Request::Switch {
        checkout: Some(id.into()),
        token,
        take_over: true,
    }
}

async fn reviewed(rig: &Rig, id: &str) -> Result<Value, rxk::protocol::Problem> {
    let token = preview(rig, id).await.token;
    rig.studio.request(take_over(id, Some(token))).await
}

#[tokio::test]
async fn matching_scripts_are_managed_after_a_reviewed_take_over() {
    let (rig, main, combat) = filled_like_main().await;
    let before = rig.studio.instances();
    let plan = preview(&rig, &main).await;
    assert_eq!((plan.create, plan.unchanged, plan.matching), (0, 3, 3));
    assert_eq!(
        plan.matching_paths,
        [
            "ReplicatedStorage.RxkDemo.Balance",
            "ReplicatedStorage.RxkDemo.Legacy",
            "ReplicatedStorage.RxkDemo.Shared",
        ]
    );
    reviewed(&rig, &main).await.unwrap();
    assert_eq!(rig.studio.instances(), before);
    assert_eq!(preview(&rig, &main).await.matching, 0);

    write(&rig.fixture.main, "demo/Balance.luau", "return 101\n");
    rig.until_source("Balance", "return 101\n").await;
    rig.studio.switch(&combat).await.unwrap();
    assert_eq!(rig.studio.names(), ["Balance", "Crit", "Shared"]);
    let id = |name: &str| rig.studio.find(name).unwrap().id;
    assert_eq!([id("Balance"), id("Shared")], [before[0].id, before[2].id]);
}

#[tokio::test]
async fn a_plain_switch_takes_nothing_over() {
    let (rig, main, combat) = filled_like_main().await;
    rig.studio.switch(&main).await.unwrap();
    assert_eq!(preview(&rig, &main).await.matching, 3);
    let refused = rig.studio.switch(&combat).await.unwrap_err();
    assert_eq!(refused.code, Code::Conflict);
    assert_eq!(refused.paths, ["ReplicatedStorage.RxkDemo.Balance"]);

    reviewed(&rig, &main).await.unwrap();
    rig.studio.switch(&combat).await.unwrap();
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 250\n");
}

#[tokio::test]
async fn a_different_script_is_named_and_nothing_is_taken_over() {
    let (rig, main, _) = filled_like_main().await;
    rig.studio.edit("Balance", "return 999\n");
    let before = rig.studio.instances();
    let refused = reviewed(&rig, &main).await.unwrap_err();
    assert_eq!(refused.code, Code::Conflict);
    assert_eq!(refused.paths, ["ReplicatedStorage.RxkDemo.Balance"]);
    assert_eq!(rig.studio.instances(), before);
    assert_eq!(preview(&rig, &main).await.matching, 2);
}

#[tokio::test]
async fn taking_over_without_a_current_preview_is_refused() {
    let (rig, main, _) = filled_like_main().await;
    let stale = preview(&rig, &main).await.token;
    rig.studio.remove("Legacy");
    for token in [None, Some(stale)] {
        let refused = rig.studio.request(take_over(&main, token)).await;
        let refused = refused.unwrap_err();
        assert_eq!(refused.code, Code::PreviewOutdated);
        assert_eq!(refused.preview.unwrap().matching, 2);
    }
    assert!(rig.status().await.active.is_none());
}

#[tokio::test]
async fn undoing_an_interrupted_take_over_keeps_the_existing_scripts() {
    let (mut rig, main, _) = filled_like_main().await;
    write(&rig.fixture.main, "demo/NewA.luau", "return 1\n");
    write(&rig.fixture.main, "demo/NewB.luau", "return 2\n");
    let before = rig.studio.instances();
    let token = preview(&rig, &main).await.token;
    rig.studio.fault(|faults| faults.crash_after_ops = Some(1));
    let answer = rig.studio.begin(take_over(&main, Some(token)));
    assert!(answer.await.is_err());
    rig.until("the disconnect", |s| s.state == SyncState::Disconnected)
        .await;
    assert_eq!(rig.studio.instances().len(), 4);

    rig.reconnect().await;
    assert_eq!(rig.blocked().await.code, Code::Interrupted);
    rig.studio.request(Request::Retry).await.unwrap();
    assert_eq!(rig.studio.instances(), before);
}
