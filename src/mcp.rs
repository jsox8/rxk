use std::path::Path;
use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::schemars::{self, JsonSchema};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep, timeout_at};

use crate::cli::{Client, unreadable};
use crate::home::Home;
use crate::protocol::{CheckoutInfo, Code, Problem, Request, TargetInfo};

const DEFAULT_TIMEOUT_MS: u64 = 45_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const RETRY_DELAY: Duration = Duration::from_millis(250);

const INSTRUCTIONS: &str = "\
rxk keeps an open Roblox Studio place in step with one Git worktree. \
Call worktree_bind first with the absolute path of the directory you are editing, and again if you move to another worktree. \
After saving files, call sync_ensure with their paths. If rxk.json has several targets (places), name one; for shared code call it once per target. Only its success means Studio holds that code; a saved file, a finished build or an old result does not. \
rxk never switches worktrees for you. If you get inactive_worktree, tell the developer instead of working around it. \
Code already running in a playtest is not reloaded.";

#[derive(Deserialize, JsonSchema)]
struct BindArguments {
    #[schemars(description = "Absolute path of the directory you are working in.")]
    directory: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct PreviewArguments {
    #[schemars(description = "Target name from rxk.json. Only needed when there are several.")]
    target: Option<String>,
    #[schemars(description = "Worktree ID from worktree_list.")]
    checkout_id: String,
}

#[derive(Deserialize, JsonSchema)]
struct StatusArguments {
    #[schemars(description = "Target name from rxk.json. Leave out to see all of them.")]
    target: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ExplainArguments {
    #[schemars(description = "Target name from rxk.json. Leave out to see all of them.")]
    target: Option<String>,
    #[schemars(
        description = "Source or output file, absolute or relative to the bound worktree's root."
    )]
    path: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct EnsureArguments {
    #[schemars(description = "Target name from rxk.json. Only needed when there are several.")]
    target: Option<String>,
    #[schemars(
        description = "Files you changed or deleted, absolute or relative to the bound worktree's root. Empty checks everything without naming files."
    )]
    #[serde(default)]
    paths: Vec<String>,
    #[schemars(description = "How long to wait, in milliseconds. Default 45000, most 600000.")]
    timeout_ms: Option<u64>,
}

#[derive(Clone)]
struct Bound {
    id: String,
    directory: String,
}

struct Bridge {
    home: Home,
    port: u16,
    bound: Mutex<Option<Bound>>,
}

fn reply(answer: Result<Value, Problem>) -> CallToolResult {
    match answer {
        Ok(value) => CallToolResult::structured(value),
        Err(problem) => CallToolResult::structured_error(json!(problem)),
    }
}

fn not_bound(message: impl Into<String>) -> Problem {
    Problem::new(Code::WorktreeNotBound, message)
        .with_action("Call worktree_bind with the absolute path of the directory you are editing.")
}

fn may_clear_by_itself(code: Code) -> bool {
    matches!(
        code,
        Code::Busy | Code::Disconnected | Code::SourceChanged | Code::Timeout
    )
}

async fn ask<T: DeserializeOwned>(
    client: &mut Client,
    target: &str,
    request: &Request,
) -> Result<T, Problem> {
    let value = client.ask(Some(target), request).await?;
    serde_json::from_value(value).map_err(|_| unreadable())
}

async fn chosen(client: &mut Client, wanted: Option<String>) -> Result<Vec<String>, Problem> {
    match wanted {
        Some(target) => Ok(vec![target]),
        None => {
            let targets: Vec<TargetInfo> = client.targets().await?;
            Ok(targets.into_iter().map(|target| target.name).collect())
        }
    }
}

#[tool_router]
impl Bridge {
    async fn connect(&self) -> Result<Client, Problem> {
        Client::connect(self.port, &self.home).await
    }

    async fn locate(
        client: &mut Client,
        directory: &str,
    ) -> Result<Vec<(String, CheckoutInfo)>, Problem> {
        let request = Request::Locate {
            directory: directory.to_string(),
        };
        let mut found = Vec::new();
        for target in chosen(client, None).await? {
            let checkout = ask(client, &target, &request).await?;
            found.push((target, checkout));
        }
        Ok(found)
    }

    async fn scope(&self, client: &mut Client) -> Result<String, Problem> {
        let bound = self.bound.lock().await.clone();
        let bound = bound.ok_or_else(|| not_bound("no worktree is bound yet"))?;
        let request = Request::Locate {
            directory: bound.directory.clone(),
        };
        let first = chosen(client, None).await?.remove(0);
        let current: CheckoutInfo = ask(client, &first, &request).await?;
        if current.id == bound.id {
            Ok(bound.id)
        } else {
            Err(not_bound(format!(
                "{} is now worktree {}, not {}",
                bound.directory, current.id, bound.id
            )))
        }
    }

    async fn bind(&self, directory: String) -> Result<Value, Problem> {
        if !Path::new(&directory).is_absolute() {
            return Err(not_bound(format!("`{directory}` is not an absolute path")));
        }
        let found = Self::locate(&mut self.connect().await?, &directory).await?;
        let (_, checkout) = &found[0];
        *self.bound.lock().await = Some(Bound {
            id: checkout.id.clone(),
            directory,
        });
        let targets: Vec<Value> = found
            .iter()
            .map(|(target, seen)| {
                json!({ "target": target, "active": seen.active, "build": seen.build })
            })
            .collect();
        Ok(json!({
            "worktreeId": checkout.id,
            "label": checkout.label,
            "path": checkout.path,
            "dirty": checkout.dirty,
            "targets": targets,
        }))
    }

    async fn bound_id(&self) -> Option<String> {
        self.bound.lock().await.as_ref().map(|b| b.id.clone())
    }

    async fn attempt(&self, target: Option<&str>, paths: &[String]) -> Result<Value, Problem> {
        let mut client = self.connect().await?;
        let checkout = self.scope(&mut client).await?;
        let paths = paths.to_vec();
        client
            .ask(target, &Request::Ensure { checkout, paths })
            .await
    }

    async fn ensure(&self, arguments: EnsureArguments) -> Result<Value, Problem> {
        let limit = arguments.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let limit = limit.min(MAX_TIMEOUT_MS);
        let deadline = Instant::now() + Duration::from_millis(limit);
        let mut last: Option<Problem> = None;
        loop {
            let attempt = self.attempt(arguments.target.as_deref(), &arguments.paths);
            match timeout_at(deadline, attempt).await {
                Ok(Err(problem)) if may_clear_by_itself(problem.code) => last = Some(problem),
                Ok(answer) => return answer,
                Err(_) => {}
            }
            if Instant::now() + RETRY_DELAY >= deadline {
                let reason = last.map_or_else(
                    || "rxk is still working on it".to_string(),
                    |problem| problem.message,
                );
                return Err(Problem::new(
                    Code::Timeout,
                    format!("not verified within {limit} ms: {reason}"),
                )
                .with_action("Studio may not hold this code. Check sync_status, then try again."));
            }
            sleep(RETRY_DELAY).await;
        }
    }

    #[tool(
        description = "Say which directory you are working in. Call this first, and again after moving to another worktree. Returns that worktree and which targets (places) currently show it.",
        annotations(read_only_hint = true)
    )]
    async fn worktree_bind(
        &self,
        Parameters(arguments): Parameters<BindArguments>,
    ) -> CallToolResult {
        reply(self.bind(arguments.directory).await)
    }

    #[tool(
        description = "List the repository's Git worktrees with their IDs, uncommitted changes and build state, and which one each target (place) shows.",
        annotations(read_only_hint = true)
    )]
    async fn worktree_list(&self) -> CallToolResult {
        let answer = async {
            let mut client = self.connect().await?;
            let mut targets = Vec::new();
            for target in chosen(&mut client, None).await? {
                let worktrees: Value = ask(&mut client, &target, &Request::WorktreeList).await?;
                targets.push(json!({ "target": target, "worktrees": worktrees }));
            }
            Ok(json!({ "targets": targets, "boundWorktreeId": self.bound_id().await }))
        };
        reply(answer.await)
    }

    #[tool(
        description = "Show what switching Studio to a worktree would create, update and remove. Changes nothing in Studio, but runs that worktree's approved build if its output is out of date. Only the developer switches.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn worktree_preview(
        &self,
        Parameters(arguments): Parameters<PreviewArguments>,
    ) -> CallToolResult {
        let answer = async {
            let mut client = self.connect().await?;
            let checkout = Some(arguments.checkout_id);
            client
                .ask(arguments.target.as_deref(), &Request::Preview { checkout })
                .await
        };
        reply(answer.await)
    }

    #[tool(
        description = "Report for each target the active worktree, place, build state, desired and verified revisions, pending paths and last problem. Works while the service is stopped, and then says how to start it.",
        annotations(read_only_hint = true)
    )]
    async fn sync_status(
        &self,
        Parameters(arguments): Parameters<StatusArguments>,
    ) -> CallToolResult {
        let answer = async {
            let mut client = self.connect().await?;
            let mut targets: Vec<Value> = Vec::new();
            for target in chosen(&mut client, arguments.target).await? {
                targets.push(ask(&mut client, &target, &Request::Status).await?);
            }
            let bound = self.bound_id().await;
            Ok::<Value, Problem>(json!({ "targets": targets, "boundWorktreeId": bound }))
        };
        reply(match answer.await {
            Err(problem) if problem.code == Code::NotRunning => {
                Ok(json!({ "state": "not_running", "problem": problem }))
            }
            answer => answer,
        })
    }

    #[tool(
        description = "Explain for each target where a source or output file of the bound worktree ends up in Studio, or why it does not. Says so when the answer is ambiguous.",
        annotations(read_only_hint = true)
    )]
    async fn sync_explain(
        &self,
        Parameters(arguments): Parameters<ExplainArguments>,
    ) -> CallToolResult {
        let answer = async {
            let mut client = self.connect().await?;
            let checkout = self.scope(&mut client).await?;
            let request = Request::Explain {
                checkout,
                path: arguments.path,
            };
            let mut targets: Vec<Value> = Vec::new();
            for target in chosen(&mut client, arguments.target).await? {
                targets.push(ask(&mut client, &target, &request).await?);
            }
            Ok(json!({ "targets": targets }))
        };
        reply(answer.await)
    }

    #[tool(
        description = "Build if configured, sync the bound worktree and read the result back from Studio. Success means Studio holds the current contents of the given files. State `verified` includes a proven build; `output_verified` means rxk did not see the files being compiled. Fails with build_failed, inactive_worktree, paused, conflict and similar codes, and never switches worktrees.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn sync_ensure(
        &self,
        Parameters(arguments): Parameters<EnsureArguments>,
    ) -> CallToolResult {
        reply(self.ensure(arguments).await)
    }
}

#[tool_handler]
impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("rxk", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

pub async fn serve(port: u16, home: Home) -> Result<(), Problem> {
    let bridge = Bridge {
        home,
        port,
        bound: Mutex::new(None),
    };
    let failed = |error: String| Problem::new(Code::Protocol, format!("MCP: {error}"));
    let service = bridge
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| failed(error.to_string()))?;
    service
        .waiting()
        .await
        .map_err(|error| failed(error.to_string()))?;
    Ok(())
}
