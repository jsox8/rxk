use std::fs;

use rxk::git::Repository;

use crate::support::fixture::{self, git, write};

struct Repo {
    _directory: tempfile::TempDir,
    fixture: fixture::Fixture,
    repository: Repository,
}

async fn repo() -> Repo {
    let directory = tempfile::tempdir().unwrap();
    let fixture = fixture::create(directory.path());
    let repository = Repository::discover(&fixture.combat).await.unwrap();
    Repo {
        _directory: directory,
        fixture,
        repository,
    }
}

#[tokio::test]
async fn discovers_agent_worktrees_detached_heads_and_dirt() {
    let repo = repo().await;
    let main = &repo.fixture.main;
    let agent = main.join(".claude/worktrees/agent one");
    git(
        main,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            agent.to_str().unwrap(),
        ],
    );
    write(&agent, "demo/Balance.luau", "return 1\n");

    let checkouts = repo.repository.checkouts().await.unwrap();
    assert_eq!(checkouts.len(), 3);
    let labels: Vec<String> = checkouts.iter().map(|c| c.label()).collect();
    assert_eq!(labels[0], "main");
    assert!(labels.contains(&"combat".into()));
    let detached = checkouts.iter().find(|c| c.branch.is_none()).unwrap();
    assert!(detached.label().starts_with("detached "));
    assert_eq!(detached.path, fs::canonicalize(&agent).unwrap());
    assert_eq!(detached.is_dirty().await, Some(true));
    let combat = checkouts.iter().find(|c| c.label() == "combat").unwrap();
    assert_eq!(combat.is_dirty().await, Some(false));
    for checkout in &checkouts {
        checkout.verify().unwrap();
    }
}

#[tokio::test]
async fn identity_survives_moves_but_not_path_reuse() {
    let repo = repo().await;
    let main = &repo.fixture.main;
    let old_path = repo.fixture.combat.to_str().unwrap();
    let original = repo
        .repository
        .checkout_at(&repo.fixture.combat)
        .await
        .unwrap();

    let moved = repo.fixture.combat.with_file_name("moved");
    git(
        main,
        &["worktree", "move", old_path, moved.to_str().unwrap()],
    );
    assert!(original.verify().is_err());
    let found = repo.repository.checkout(&original.id).await.unwrap();
    assert_eq!(found.path, moved);

    git(main, &["worktree", "remove", moved.to_str().unwrap()]);
    git(main, &["worktree", "add", "--quiet", old_path, "combat"]);
    assert!(repo.repository.checkout(&original.id).await.is_err());
    assert!(original.verify().is_err());
    let reused = repo
        .repository
        .checkout_at(&repo.fixture.combat)
        .await
        .unwrap();
    assert_ne!(reused.id, original.id);
}

#[tokio::test]
async fn a_branch_change_keeps_the_checkout_identity() {
    let repo = repo().await;
    let before = repo
        .repository
        .checkout_at(&repo.fixture.combat)
        .await
        .unwrap();
    git(
        &repo.fixture.combat,
        &["switch", "--quiet", "--create", "other"],
    );
    let after = repo.repository.checkout(&before.id).await.unwrap();
    assert_eq!(after.label(), "other");
    before.verify().unwrap();
}

#[tokio::test]
async fn discovery_does_not_touch_the_index() {
    let repo = repo().await;
    let main = &repo.fixture.main;
    let index = main.join(".git/index");
    let file = main.join("demo/Balance.luau");
    let text = fs::read(&file).unwrap();
    fs::write(&file, text).unwrap();
    let before = fs::read(&index).unwrap();
    for checkout in repo.repository.checkouts().await.unwrap() {
        checkout.is_dirty().await;
    }
    assert_eq!(fs::read(&index).unwrap(), before);
}

#[tokio::test]
async fn a_replaced_directory_is_not_mistaken_for_the_checkout() {
    let repo = repo().await;
    let combat = &repo.fixture.combat;
    let checkout = repo.repository.checkout_at(combat).await.unwrap();
    fs::remove_dir_all(combat).unwrap();
    fs::create_dir_all(combat).unwrap();
    git(combat, &["init", "--quiet"]);
    assert!(checkout.verify().is_err());
    assert!(repo.repository.checkout(&checkout.id).await.is_err());
}
