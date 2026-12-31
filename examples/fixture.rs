#[path = "../tests/it/support/fixture.rs"]
mod fixture;

fn main() {
    let Some(base) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run --example fixture -- <new directory>");
        std::process::exit(2);
    };
    let base = std::path::PathBuf::from(base);
    if base.exists() {
        eprintln!("{} already exists; choose a new directory", base.display());
        std::process::exit(1);
    }
    let created = fixture::create(&base);
    println!("main    {}", created.main.display());
    println!("combat  {}", created.combat.display());
}
