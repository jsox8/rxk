use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::UNIX_EPOCH;

use tokio::process::Command;
use tokio::task::JoinSet;

use crate::manifest::digest;
use crate::protocol::{Code, Problem};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub id: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    registration: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Repository {
    pub common_dir: PathBuf,
    pub start: PathBuf,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Listed {
    path: String,
    head: String,
    branch: Option<String>,
    usable: bool,
}

fn problem(message: impl Into<String>) -> Problem {
    Problem::new(Code::Git, message)
}

async fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, Problem> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| problem(format!("cannot run git: {error}")))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let message = String::from_utf8_lossy(&output.stderr);
    Err(problem(format!("{}: {}", dir.display(), message.trim())))
}

struct Resolved {
    git_dir: PathBuf,
    common_dir: PathBuf,
    top_level: PathBuf,
}

async fn resolve(dir: &Path) -> Result<Resolved, Problem> {
    let output = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--show-toplevel",
        ],
    )
    .await?;
    let text = String::from_utf8(output).map_err(|_| problem("paths must be valid UTF-8"))?;
    let lines: Vec<&str> = text.lines().collect();
    let [git_dir, common_dir, top_level] = lines[..] else {
        return Err(problem(format!("unusual path at {}", dir.display())));
    };
    let real = |path: &str| {
        fs::canonicalize(path).map_err(|error| problem(format!("cannot resolve {path}: {error}")))
    };
    Ok(Resolved {
        git_dir: real(git_dir)?,
        common_dir: real(common_dir)?,
        top_level: real(top_level)?,
    })
}

fn parse_worktrees(output: &[u8]) -> Result<Vec<Listed>, Problem> {
    let text = std::str::from_utf8(output).map_err(|_| problem("paths must be valid UTF-8"))?;
    let mut listed = Vec::new();
    for record in text.split("\0\0").filter(|record| !record.is_empty()) {
        let mut entry = Listed {
            usable: true,
            ..Listed::default()
        };
        for field in record.split('\0') {
            match field.split_once(' ').unwrap_or((field, "")) {
                ("worktree", path) => entry.path = path.into(),
                ("HEAD", head) => entry.head = head.into(),
                ("branch", name) => {
                    let short = name.strip_prefix("refs/heads/").unwrap_or(name);
                    entry.branch = Some(short.into());
                }
                ("bare" | "prunable", _) => entry.usable = false,
                _ => {}
            }
        }
        listed.push(entry);
    }
    Ok(listed)
}

fn registration_id(registration: &Path) -> std::io::Result<String> {
    let meta = fs::metadata(registration)?;
    let created = meta
        .created()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_nanos());
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    let key = format!("{}\n{created}\n{inode}", registration.display());
    Ok(format!("wt-{}", &digest(key.as_bytes())[..10]))
}

impl Repository {
    pub async fn discover(dir: &Path) -> Result<Repository, Problem> {
        let resolved = resolve(dir).await?;
        Ok(Repository {
            common_dir: resolved.common_dir,
            start: resolved.top_level,
        })
    }

    pub fn key(&self) -> String {
        self.common_dir.display().to_string()
    }

    pub async fn checkouts(&self) -> Result<Vec<Checkout>, Problem> {
        let output = git(&self.common_dir, &["worktree", "list", "--porcelain", "-z"]).await?;
        let mut tasks = JoinSet::new();
        for (index, listed) in parse_worktrees(&output)?.into_iter().enumerate() {
            if !listed.usable {
                continue;
            }
            let common_dir = self.common_dir.clone();
            tasks.spawn(async move {
                let resolved = resolve(Path::new(&listed.path)).await.ok()?;
                let registered = fs::canonicalize(&listed.path).ok()?;
                if resolved.common_dir != common_dir || resolved.top_level != registered {
                    return None;
                }
                let checkout = Checkout {
                    id: registration_id(&resolved.git_dir).ok()?,
                    path: registered,
                    branch: listed.branch,
                    head: listed.head,
                    registration: resolved.git_dir,
                };
                Some((index, checkout))
            });
        }
        let mut found: Vec<(usize, Checkout)> =
            tasks.join_all().await.into_iter().flatten().collect();
        found.sort_by_key(|(index, _)| *index);
        Ok(found.into_iter().map(|(_, checkout)| checkout).collect())
    }

    pub async fn checkout(&self, id: &str) -> Result<Checkout, Problem> {
        self.checkouts()
            .await?
            .into_iter()
            .find(|checkout| checkout.id == id)
            .ok_or_else(|| unavailable(id))
    }

    pub async fn checkout_containing(&self, directory: &Path) -> Result<Checkout, Problem> {
        let resolved = resolve(directory).await?;
        if resolved.common_dir != self.common_dir {
            return Err(problem(format!(
                "{} belongs to a different repository than the one rxk is serving ({})",
                directory.display(),
                self.key()
            )));
        }
        self.checkout_at(&resolved.top_level).await
    }

    pub async fn checkout_at(&self, path: &Path) -> Result<Checkout, Problem> {
        self.checkouts()
            .await?
            .into_iter()
            .find(|checkout| checkout.path == path)
            .ok_or_else(|| problem(format!("{} is not a registered checkout", path.display())))
    }
}

fn unavailable(id: &str) -> Problem {
    Problem::new(
        Code::CheckoutMissing,
        format!("there is no usable checkout with the ID `{id}`"),
    )
    .with_action("Run `rxk worktree list` for the current IDs. Studio keeps its last good state.")
}

impl Checkout {
    pub fn label(&self) -> String {
        match &self.branch {
            Some(branch) => branch.clone(),
            None => format!("detached {}", self.head.get(..8).unwrap_or(&self.head)),
        }
    }

    pub fn verify(&self) -> Result<(), Problem> {
        let registered = registration_id(&self.registration).is_ok_and(|id| id == self.id);
        if registered && self.linked_registration().as_ref() == Some(&self.registration) {
            Ok(())
        } else {
            Err(unavailable(&self.id))
        }
    }

    fn linked_registration(&self) -> Option<PathBuf> {
        let link = self.path.join(".git");
        if link.is_dir() {
            return fs::canonicalize(link).ok();
        }
        let text = fs::read_to_string(link).ok()?;
        let target = text.strip_prefix("gitdir:")?.trim();
        fs::canonicalize(self.path.join(target)).ok()
    }

    pub async fn is_dirty(&self) -> Option<bool> {
        git(&self.path, &["status", "--porcelain", "-z"])
            .await
            .ok()
            .map(|output| !output.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branches_detached_heads_and_unusable_entries() {
        let output = b"worktree /a b/main\0HEAD 1111\0branch refs/heads/main\0\0\
            worktree /c\0HEAD 2222\0detached\0\0\
            worktree /d\0HEAD 3333\0branch refs/heads/x/y\0prunable gone\0\0\
            worktree /e.git\0bare\0\0";
        let listed = parse_worktrees(output).unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0].path, "/a b/main");
        assert_eq!(listed[0].branch.as_deref(), Some("main"));
        assert_eq!(listed[1].branch, None);
        assert_eq!(listed[2].branch.as_deref(), Some("x/y"));
        assert!(listed[1].usable && !listed[2].usable && !listed[3].usable);
    }
}
