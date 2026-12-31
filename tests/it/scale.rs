use std::time::{Duration, Instant};

use crate::support::Rig;
use crate::support::fixture::{self, write};

const SCRIPTS: usize = 3000;

async fn large() -> Rig {
    let directory = tempfile::tempdir().unwrap();
    let fixture = fixture::create(&directory.path().join("repo"));
    for checkout in [&fixture.main, &fixture.combat] {
        std::fs::remove_dir_all(checkout.join("demo")).unwrap();
        for index in 0..SCRIPTS {
            let value = if index < 6 && checkout == &fixture.combat {
                1
            } else {
                0
            };
            let body = format!("return {value} -- {index}\n{}", "-- body\n".repeat(200));
            write(
                checkout,
                &format!("demo/P{}/M{index}.luau", index / 100),
                &body,
            );
        }
        fixture::commit(checkout, "Add many scripts");
    }
    Rig::with(directory, fixture).await
}

#[tokio::test]
async fn switching_large_checkouts_writes_only_what_differs() {
    let rig = large().await;
    let (main, combat) = (rig.main_id().await, rig.combat_id().await);

    let clock = Instant::now();
    rig.studio.switch(&main).await.unwrap();
    println!("first sync of {SCRIPTS} scripts: {:?}", clock.elapsed());
    let clock = Instant::now();
    rig.studio.switch(&combat).await.unwrap();
    println!("switch with 6 changes: {:?}", clock.elapsed());
    assert_eq!(rig.studio.applied().last().unwrap().1, 6);
    assert_eq!(rig.status().await.writes, 6);

    let clock = Instant::now();
    write(&rig.fixture.combat, "demo/P9/M999.luau", "return 'warm'\n");
    rig.until_source("P9/M999", "return 'warm'\n").await;
    println!("one live edit: {:?}", clock.elapsed());
    assert_eq!(rig.status().await.writes, 1);
}

async fn seen(rig: &Rig, name: &str, source: &str) {
    let clock = Instant::now();
    while rig.studio.source(name).as_deref() != Some(source) {
        assert!(
            clock.elapsed() < Duration::from_secs(10),
            "{name} never arrived"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

fn report(label: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let at = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
    println!(
        "{label}: n={} median={:.1?} p95={:.1?} max={:.1?}",
        samples.len(),
        at(50),
        at(95),
        at(100)
    );
}

#[tokio::test]
#[ignore = "prints latency figures; run in release mode"]
async fn measure_latency_against_a_fake_studio() {
    let mut rig = large().await;
    let main = rig.main_id().await;
    let clock = Instant::now();
    rig.studio.switch(&main).await.unwrap();
    println!("first sync of {SCRIPTS} scripts: {:.1?}", clock.elapsed());

    let mut edits = Vec::new();
    for index in 0..100 {
        let source = format!("return {index}\n");
        tokio::time::sleep(Duration::from_millis(120)).await;
        let clock = Instant::now();
        write(&rig.fixture.main, "demo/P9/M999.luau", &source);
        seen(&rig, "P9/M999", &source).await;
        edits.push(clock.elapsed());
    }
    report("save to Studio write", edits);

    let clock = Instant::now();
    for index in 0..50 {
        write(
            &rig.fixture.main,
            &format!("demo/P1/M{}.luau", 100 + index),
            "return 'b'\n",
        );
    }
    for index in 0..50 {
        seen(&rig, &format!("P1/M{}", 100 + index), "return 'b'\n").await;
    }
    println!("burst of 50 files: {:.1?}", clock.elapsed());

    let mut restarts = Vec::new();
    for index in 0..10 {
        rig.stop().await;
        let source = format!("return 'restart {index}'\n");
        write(&rig.fixture.main, "demo/P9/M999.luau", &source);
        let clock = Instant::now();
        rig.start().await;
        rig.reconnect().await;
        seen(&rig, "P9/M999", &source).await;
        restarts.push(clock.elapsed());
    }
    report("daemon start to caught up", restarts);
}
