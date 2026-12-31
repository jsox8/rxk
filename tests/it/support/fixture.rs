use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const RXK_JSON: &str = r#"{
  "target": "demo",
  "roots": [
    { "path": "demo", "instance": ["ReplicatedStorage", "RxkDemo"] }
  ]
}
"#;

pub struct Fixture {
    pub main: PathBuf,
    pub combat: PathBuf,
}

pub fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=rxk Fixture"])
        .args(["-c", "user.email=fixture@rxk.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "init.defaultBranch=main"])
        .args(["-c", "gc.auto=0"])
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub fn write(dir: &Path, rel: &str, text: &str) -> PathBuf {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().expect("files have a parent")).expect("create directory");
    fs::write(&path, text).expect("write file");
    path
}

pub fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "--all"]);
    git(dir, &["commit", "--quiet", "--message", message]);
}

pub fn create(base: &Path) -> Fixture {
    fs::create_dir_all(base).expect("create base");
    let base = fs::canonicalize(base).expect("resolve base");
    let main = base.join("main");
    let combat = base.join("work trees").join("combat");
    fs::create_dir_all(&main).expect("create main");
    git(&main, &["init", "--quiet"]);
    write(&main, "rxk.json", RXK_JSON);
    write(&main, "demo/Balance.luau", "return 100\n");
    write(&main, "demo/Shared.luau", "return \"same\"\n");
    write(&main, "demo/Legacy.luau", "return \"legacy\"\n");
    commit(&main, "Add main fixture");

    let path = combat.to_str().expect("fixture paths are UTF-8");
    git(&main, &["worktree", "add", "--quiet", "-b", "combat", path]);
    write(&combat, "demo/Balance.luau", "return 250\n");
    write(&combat, "demo/Crit.luau", "return \"crit\"\n");
    fs::remove_file(combat.join("demo/Legacy.luau")).expect("remove Legacy");
    commit(&combat, "Change combat balance");
    Fixture { main, combat }
}
