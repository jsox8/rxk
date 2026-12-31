use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::project::directory;

const MAX_NOTES: usize = 5;
const TYPES_ONLY: &[&str] = &["@rbxts/types", "@rbxts/compiler-types"];

fn read(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn dependencies(package: &Value) -> impl Iterator<Item = &String> {
    let listed = package["dependencies"].as_object().into_iter().flatten();
    listed
        .map(|(name, _)| name)
        .filter(|name| !TYPES_ONLY.contains(&name.as_str()))
}

#[derive(Default)]
pub struct Report {
    pub notes: Vec<String>,
    pub files: Vec<String>,
}

fn upward<'a>(dir: &'a str, base: &Path, file: &str) -> Option<&'a str> {
    let mut current = dir;
    loop {
        if base.join(current).join(file).is_file() {
            return Some(current);
        }
        if current.is_empty() {
            return None;
        }
        current = directory(current);
    }
}

fn beside(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

pub fn check(base: &Path, dir: &str, scopes: &[&str]) -> Report {
    let mut report = Report::default();
    let scopes: Vec<(&str, &str)> = scopes
        .iter()
        .filter_map(|path| path.rsplit_once('/'))
        .filter(|(modules, scope)| modules.ends_with("node_modules") && scope.starts_with('@'))
        .collect();
    if scopes.is_empty() {
        return report;
    }
    let modules_of = |name: &str| {
        let scope = name.split('/').next()?;
        scopes
            .iter()
            .find(|(_, mapped)| *mapped == scope)
            .map(|(modules, _)| base.join(modules))
    };
    if let Some(at) = upward(dir, base, "package.json") {
        let file = beside(at, "package.json");
        let declared = read(&base.join(&file)).unwrap_or_default();
        report.files.push(file);
        for name in dependencies(&declared) {
            if modules_of(name).is_some_and(|modules| !modules.join(name).exists()) {
                let note = format!("{name} is in package.json but not installed");
                report.notes.push(note);
            }
        }
    }
    for (modules, scope) in &scopes {
        let scope_dir = base.join(modules).join(scope);
        for package in fs::read_dir(&scope_dir).into_iter().flatten().flatten() {
            let Some(manifest) = read(&package.path().join("package.json")) else {
                continue;
            };
            for name in dependencies(&manifest) {
                let nested = package.path().join("node_modules").join(name);
                if modules_of(name).is_some_and(|m| !m.join(name).exists() && !nested.exists()) {
                    report.notes.push(format!(
                        "{scope}/{} needs {name}, which is not installed next to it; with pnpm, use node-linker=hoisted",
                        package.file_name().to_string_lossy()
                    ));
                }
            }
        }
    }
    outdated(base, dir, &mut report);
    report.notes.sort();
    report.notes.truncate(MAX_NOTES);
    report
}

fn outdated(base: &Path, dir: &str, report: &mut Report) {
    let managers = [
        ("pnpm-lock.yaml", "node_modules/.pnpm/lock.yaml", "pnpm"),
        (
            "package-lock.json",
            "node_modules/.package-lock.json",
            "npm",
        ),
    ];
    for (lock, record, manager) in managers {
        let Some(at) = upward(dir, base, lock) else {
            continue;
        };
        let files = [beside(at, lock), beside(at, record)];
        let [wanted, installed] = files.each_ref().map(|file| base.join(file));
        let differs = match manager {
            "pnpm" => {
                fs::read(&installed).is_ok_and(|bytes| fs::read(&wanted).is_ok_and(|w| w != bytes))
            }
            _ => npm_differs(&wanted, &installed).unwrap_or(false),
        };
        if differs {
            report.notes.push(format!(
                "installed packages differ from {lock}; run {manager} install"
            ));
        }
        report.files.extend(files);
        return;
    }
}

fn npm_differs(wanted: &Path, installed: &Path) -> Option<bool> {
    let (wanted, installed) = (read(wanted)?, read(installed)?);
    let mut packages = installed["packages"].as_object()?.iter();
    Some(packages.any(|(key, package)| {
        let version = &wanted["packages"][key]["version"];
        package["version"].is_string() && *version != package["version"]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(base: &Path, rel: &str, text: &str) {
        let path = base.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn flags_missing_unreachable_and_outdated_packages() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let scopes = ["apps/lobby/node_modules/@rbxts"];
        write(
            base,
            "apps/lobby/package.json",
            r#"{"dependencies":{"@rbxts/a":"1","@rbxts/gone":"1","@rbxts/types":"1","left-pad":"1"}}"#,
        );
        write(
            base,
            "apps/lobby/node_modules/@rbxts/a/package.json",
            r#"{"dependencies":{"@rbxts/deep":"1","@rbxts/types":"1"}}"#,
        );
        write(
            base,
            "package-lock.json",
            r#"{"packages":{"node_modules/@rbxts/a":{"version":"2.0.0"}}}"#,
        );
        write(
            base,
            "node_modules/.package-lock.json",
            r#"{"packages":{"node_modules/@rbxts/a":{"version":"1.0.0"}}}"#,
        );
        let report = check(base, "apps/lobby", &scopes);
        let found = report.notes;
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found[0].starts_with("@rbxts/a needs @rbxts/deep"));
        assert!(found[1].starts_with("@rbxts/gone is in package.json"));
        assert!(found[2].contains("npm install"));
        let files = ["apps/lobby/package.json", "package-lock.json"];
        assert!(
            files
                .iter()
                .all(|file| report.files.contains(&file.to_string()))
        );

        write(base, "apps/lobby/node_modules/@rbxts/gone/init.lua", "");
        write(
            base,
            "apps/lobby/node_modules/@rbxts/a/node_modules/@rbxts/deep/init.lua",
            "",
        );
        write(
            base,
            "node_modules/.package-lock.json",
            r#"{"packages":{"node_modules/@rbxts/a":{"version":"2.0.0"}}}"#,
        );
        assert_eq!(check(base, "apps/lobby", &scopes).notes, [""; 0]);
    }
}
