#[path = "../tests/it/support/fixture.rs"]
mod fixture;

const PLACES: &str = r#"{
  "packages": { "combat": { "root": "packages/combat", "output": "out" } },
  "targets": {
    "lobby": { "project": "apps/lobby/default.project.json", "dependsOn": ["combat"] },
    "match": { "project": "apps/match/default.project.json", "dependsOn": ["combat"] }
  }
}
"#;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (base, two_places) = match &arguments[..] {
        [base] => (base, false),
        [base, option] if option == "--places" => (base, true),
        _ => {
            eprintln!("usage: cargo run --example fixture -- <new directory> [--places]");
            std::process::exit(2);
        }
    };
    let base = std::path::PathBuf::from(base);
    if base.exists() {
        eprintln!("{} already exists; choose a new directory", base.display());
        std::process::exit(1);
    }
    if two_places {
        let (main, other) = fixture::places(&base, PLACES);
        println!("main    {}", main.display());
        println!("other   {}", other.display());
    } else {
        let created = fixture::create(&base);
        println!("main    {}", created.main.display());
        println!("combat  {}", created.combat.display());
    }
}
