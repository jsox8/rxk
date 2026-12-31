use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::config::Step;
use crate::manifest::{Digest, digest};
use crate::protocol::{Code, Problem};

const MAX_DIAGNOSTICS: usize = 4000;

pub fn fingerprint(checkout: &Path, inputs: &[String]) -> Result<Digest, Problem> {
    let mut lines = Vec::new();
    for input in inputs {
        collect(&checkout.join(input), &mut lines).map_err(|error| {
            Problem::new(
                Code::BuildFailed,
                format!("cannot read build input `{input}`: {error}"),
            )
        })?;
    }
    lines.sort();
    Ok(digest(lines.join("\n").as_bytes()))
}

fn collect(path: &Path, lines: &mut Vec<String>) -> std::io::Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            collect(&entry?.path(), lines)?;
        }
    } else {
        lines.push(format!("{} {}", path.display(), digest(&fs::read(path)?)));
    }
    Ok(())
}

pub async fn run(checkout: &Path, build: &Step) -> Result<(), Problem> {
    let mut child = Command::new(&build.command[0])
        .args(&build.command[1..])
        .current_dir(checkout.join(&build.dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            Problem::new(
                Code::BuildFailed,
                format!("cannot start `{}`: {error}", build.command[0]),
            )
        })?;
    let stdout = tail(child.stdout.take().expect("stdout is piped"));
    let stderr = tail(child.stderr.take().expect("stderr is piped"));
    let finished = async { tokio::join!(stdout, stderr, child.wait()) };
    let limit = Duration::from_secs(build.timeout_seconds);
    let Ok((stdout, stderr, status)) = tokio::time::timeout(limit, finished).await else {
        return Err(Problem::new(
            Code::BuildFailed,
            format!(
                "the build of {} did not finish within {} s",
                build.name, build.timeout_seconds
            ),
        ));
    };
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(Problem::new(
            Code::BuildFailed,
            format!(
                "the build of {} failed ({status})\n{}",
                build.name,
                [stdout, stderr].join("\n").trim()
            ),
        )
        .with_action("Fix the build; Studio keeps its last good state.")),
        Err(error) => Err(Problem::new(Code::BuildFailed, error.to_string())),
    }
}

async fn tail(mut stream: impl AsyncRead + Unpin) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(count @ 1..) = stream.read(&mut buffer).await {
        kept.extend_from_slice(&buffer[..count]);
        if kept.len() > 2 * MAX_DIAGNOSTICS {
            kept.drain(..kept.len() - MAX_DIAGNOSTICS);
        }
    }
    let start = kept.len().saturating_sub(MAX_DIAGNOSTICS);
    plain(&String::from_utf8_lossy(&kept[start..]))
}

fn plain(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' && characters.next_if_eq(&'[').is_some() {
            characters.find(|c| ('@'..='~').contains(c));
        } else if !character.is_control() || matches!(character, '\n' | '\t') {
            output.push(character);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_lose_colour_codes_and_control_characters() {
        let coloured = "\u{1b}[91merror\u{1b}[0m\u{1b}[90m TS1\u{1b}[0m\r\n\tat a.ts\u{7}";
        assert_eq!(plain(coloured), "error TS1\n\tat a.ts");
        assert_eq!(plain("cut \u{1b}[9"), "cut ");
    }

    fn build(script: &str) -> Step {
        Step {
            name: "target demo".into(),
            dir: String::new(),
            command: ["sh", "-c", script].map(String::from).to_vec(),
            inputs: vec!["src".into()],
            timeout_seconds: 1,
            output: None,
        }
    }

    #[tokio::test]
    async fn exit_status_diagnostics_and_timeouts_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &build("exit 0")).await.unwrap();
        let error = run(dir.path(), &build("echo 'src/A.ts: bad type'; exit 1"))
            .await
            .unwrap_err();
        assert!(error.message.contains("bad type"));
        let slow = run(dir.path(), &build("sleep 5")).await.unwrap_err();
        assert!(slow.message.contains("did not finish"));
    }

    #[test]
    fn fingerprint_follows_content_not_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        let file = dir.path().join("src/a.ts");
        let inputs = ["src".to_string()];
        fs::write(&file, "1").unwrap();
        let first = fingerprint(dir.path(), &inputs).unwrap();
        fs::write(&file, "1").unwrap();
        assert_eq!(fingerprint(dir.path(), &inputs).unwrap(), first);
        fs::write(&file, "2").unwrap();
        assert_ne!(fingerprint(dir.path(), &inputs).unwrap(), first);
        assert!(fingerprint(dir.path(), &["absent".into()]).is_err());
    }
}
