use std::fs;

use rxk::protocol::{Code, SyncState};

use crate::support::Rig;
use crate::support::fixture::write;

async fn on_main() -> Rig {
    let rig = Rig::new().await;
    let main = rig.main_id().await;
    rig.studio.switch(&main).await.unwrap();
    rig
}

#[tokio::test]
async fn a_saved_file_reaches_studio_in_place() {
    let rig = on_main().await;
    let before = rig.studio.find("Balance").unwrap();
    let snapshots = rig.studio.snapshots();
    write(&rig.fixture.main, "demo/Balance.luau", "return 101\r\n");
    rig.until_source("Balance", "return 101\n").await;
    assert_eq!(rig.studio.find("Balance").unwrap().id, before.id);
    assert_eq!(rig.studio.snapshots(), snapshots);
    assert_eq!(rig.status().await.writes, 1);
}

#[tokio::test]
async fn atomic_saves_and_bursts_are_coalesced() {
    let rig = on_main().await;
    let applied = rig.studio.applied().len();
    for value in 0..20 {
        let temporary = write(
            &rig.fixture.main,
            "demo/.Balance.tmp",
            &format!("return {value}\n"),
        );
        fs::rename(temporary, rig.fixture.main.join("demo/Balance.luau")).unwrap();
    }
    rig.until_source("Balance", "return 19\n").await;
    rig.quiet().await;
    assert_eq!(rig.studio.names(), ["Balance", "Legacy", "Shared"]);
    assert!(rig.studio.applied().len() - applied <= 4);
}

#[tokio::test]
async fn creates_renames_and_nested_folders_follow_the_filesystem() {
    let rig = on_main().await;
    let demo = rig.fixture.main.join("demo");
    write(&demo, "Sub/Deep/New.luau", "return 1\n");
    rig.until_source("Sub/Deep/New", "return 1\n").await;
    fs::rename(demo.join("Sub"), demo.join("Moved")).unwrap();
    rig.until_source("Moved/Deep/New", "return 1\n").await;
    rig.until("the removal", |s| s.state == SyncState::Verified)
        .await;
    assert!(rig.studio.find("Sub").is_none());
    fs::remove_dir_all(demo.join("Moved")).unwrap();
    for _ in 0..300 {
        if rig.studio.find("Moved").is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(rig.studio.names(), ["Balance", "Legacy", "Shared"]);
}

#[tokio::test]
async fn a_rebuilt_root_never_empties_studio() {
    let rig = on_main().await;
    let before = rig.studio.instances();
    let demo = rig.fixture.main.join("demo");
    fs::remove_dir_all(&demo).unwrap();
    assert_eq!(rig.blocked().await.code, Code::OutputMissing);
    assert_eq!(rig.studio.instances(), before);

    fs::create_dir(&demo).unwrap();
    rig.quiet().await;
    assert_eq!(rig.blocked().await.code, Code::OutputMissing);
    assert_eq!(rig.studio.instances(), before);

    for (name, source) in [
        ("Balance", "return 7\n"),
        ("Shared", "return \"same\"\n"),
        ("Legacy", "return \"legacy\"\n"),
    ] {
        write(&demo, &format!("{name}.luau"), source);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    rig.until_source("Balance", "return 7\n").await;
    let ids = |instances: Vec<crate::support::studio::Instance>| -> Vec<u64> {
        instances.into_iter().map(|i| i.id).collect()
    };
    assert_eq!(ids(rig.studio.instances()), ids(before));

    write(&demo, "Balance.luau", "return 8\n");
    rig.until_source("Balance", "return 8\n").await;
}

#[tokio::test]
async fn a_conflicting_studio_edit_blocks_until_it_is_resolved() {
    let rig = on_main().await;
    rig.studio.edit("Balance", "return 'studio'\n");
    write(&rig.fixture.main, "demo/Balance.luau", "return 1\n");
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::Conflict);
    assert_eq!(rig.studio.source("Balance").unwrap(), "return 'studio'\n");

    write(&rig.fixture.main, "demo/Balance.luau", "return 'studio'\n");
    rig.until("the resolution", |s| s.state == SyncState::Verified)
        .await;
    write(&rig.fixture.main, "demo/Balance.luau", "return 2\n");
    rig.until_source("Balance", "return 2\n").await;
}

#[tokio::test]
async fn invalid_files_block_with_their_path_and_recover() {
    let rig = on_main().await;
    let extra = write(&rig.fixture.main, "demo/Balance.lua", "return 0\n");
    assert_eq!(rig.blocked().await.code, Code::Ambiguous);
    fs::remove_file(extra).unwrap();
    rig.until("recovery", |s| s.state == SyncState::Verified)
        .await;
    let data = write(&rig.fixture.main, "demo/Pack/data.yaml", "a: 1\n");
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::Unsupported);
    assert_eq!(problem.paths, ["demo/Pack/data.yaml"]);
    fs::remove_dir_all(data.parent().unwrap()).unwrap();
    rig.until("recovery", |s| s.state == SyncState::Verified)
        .await;
}

#[tokio::test]
async fn data_files_sync_and_a_mistake_keeps_the_last_good_version() {
    const GOOD: &str = "return {\n\tprice = 5,\n}";
    let rig = on_main().await;
    let main = &rig.fixture.main;
    write(main, "demo/Shop.json", r#"{ "price": 5 }"#);
    rig.until_source("Shop", GOOD).await;
    assert_eq!(rig.studio.find("Shop").unwrap().class, "ModuleScript");

    write(main, "demo/Shop.json", r#"{ "price": }"#);
    let problem = rig.blocked().await;
    assert_eq!(problem.paths, ["demo/Shop.json"]);
    assert!(problem.message.contains("line 1 column 12"), "{problem}");
    assert_eq!(rig.studio.source("Shop").unwrap(), GOOD);

    write(main, "demo/Shop.json", r#"{ "price": 6, }"#);
    rig.until_source("Shop", "return {\n\tprice = 6,\n}").await;
    rig.until("recovery", |s| s.state == SyncState::Verified)
        .await;
}

#[tokio::test]
async fn every_script_class_syncs_and_a_folder_can_become_a_script() {
    let rig = on_main().await;
    let main = &rig.fixture.main;
    write(main, "demo/Boot.server.luau", "return 1\n");
    write(main, "demo/Hud.client.luau", "return 2\n");
    write(main, "demo/Pack/Child.luau", "return 3\n");
    rig.until_source("Pack/Child", "return 3\n").await;
    rig.until_source("Boot", "return 1\n").await;
    rig.until_source("Hud", "return 2\n").await;
    let class = |name: &str| rig.studio.find(name).unwrap().class;
    assert_eq!(class("Boot"), "Script");
    assert_eq!(class("Hud"), "LocalScript");
    assert_eq!(class("Pack"), "Folder");

    let child = rig.studio.find("Pack/Child").unwrap();
    let init = write(main, "demo/Pack/init.luau", "return 4\n");
    rig.until_source("Pack", "return 4\n").await;
    assert_eq!(class("Pack"), "ModuleScript");
    assert_eq!(rig.studio.find("Pack/Child").unwrap().id, child.id);
    fs::remove_file(init).unwrap();
    rig.until("the folder again", |_| class("Pack") == "Folder")
        .await;
    rig.settled().await;

    rig.studio.edit("Boot", "return 'mine'\n");
    fs::rename(
        main.join("demo/Boot.server.luau"),
        main.join("demo/Boot.luau"),
    )
    .unwrap();
    let problem = rig.blocked().await;
    assert_eq!(problem.code, Code::Conflict);
    assert_eq!(class("Boot"), "Script");
    assert_eq!(rig.studio.source("Boot").unwrap(), "return 'mine'\n");
}

#[tokio::test]
async fn a_file_rewritten_by_delete_and_create_keeps_its_instance() {
    let rig = on_main().await;
    let shared = rig.studio.find("Shared").unwrap();
    let file = rig.fixture.main.join("demo/Shared.luau");
    fs::remove_file(&file).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    fs::write(&file, "return 'rebuilt'\n").unwrap();
    rig.until_source("Shared", "return 'rebuilt'\n").await;
    assert_eq!(rig.studio.find("Shared").unwrap().id, shared.id);
}

#[tokio::test]
async fn a_rebuild_during_reconnect_keeps_its_instances() {
    let mut rig = on_main().await;
    let shared = rig.studio.find("Shared").unwrap();
    rig.stop().await;
    let file = rig.fixture.main.join("demo/Shared.luau");
    fs::remove_file(&file).unwrap();
    rig.timing.removal_settle = std::time::Duration::from_secs(1);
    let snapshots = rig.studio.snapshots();
    rig.start().await;
    rig.reconnect().await;
    while rig.studio.snapshots() == snapshots {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    fs::write(&file, "return 'rebuilt'\n").unwrap();
    rig.until_source("Shared", "return 'rebuilt'\n").await;
    assert_eq!(rig.studio.find("Shared").unwrap().id, shared.id);
}
