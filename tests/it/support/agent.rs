use std::path::Path;

use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::{ServiceExt, model::Tool};
use rxk::Problem;
use rxk::home::Home;
use rxk::protocol::Ensured;
use serde_json::{Value, json};
use tokio::process::Command;

pub struct Agent(RunningService<RoleClient, ()>);

#[derive(Debug)]
pub struct Bound {
    pub id: String,
    pub active: bool,
}

impl Agent {
    pub async fn launch(home: &Home, port: u16) -> Agent {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rxk"));
        command
            .arg("mcp")
            .current_dir(std::env::temp_dir())
            .env("RXK_HOME", home.path())
            .env("RXK_PORT", port.to_string());
        let transport = TokioChildProcess::new(command).unwrap();
        Agent(().serve(transport).await.unwrap())
    }

    pub async fn tools(&self) -> Vec<Tool> {
        self.0.list_all_tools().await.unwrap()
    }

    pub fn instructions(&self) -> String {
        let info = self.0.peer_info().unwrap();
        info.instructions.clone().unwrap()
    }

    pub async fn call(&self, tool: &str, arguments: Value) -> Result<Value, Problem> {
        let Value::Object(arguments) = arguments else {
            panic!("arguments are an object");
        };
        let request = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = self.0.call_tool(request).await.unwrap();
        let value = result.structured_content.unwrap();
        if result.is_error == Some(true) {
            Err(serde_json::from_value(value).unwrap())
        } else {
            Ok(value)
        }
    }

    pub async fn bind(&self, directory: &Path) -> Result<Bound, Problem> {
        let value = self
            .call("worktree_bind", json!({ "directory": directory }))
            .await?;
        let targets = value["targets"].as_array().unwrap();
        Ok(Bound {
            id: value["worktreeId"].as_str().unwrap().into(),
            active: targets.iter().any(|target| target["active"] == true),
        })
    }

    pub async fn ensure(&self, paths: &[&str]) -> Result<Ensured, Problem> {
        self.ensure_within(paths, 20_000).await
    }

    pub async fn ensure_within(&self, paths: &[&str], timeout_ms: u64) -> Result<Ensured, Problem> {
        self.ensure_in("demo", paths, timeout_ms).await
    }

    pub async fn ensure_in(
        &self,
        target: &str,
        paths: &[&str],
        timeout_ms: u64,
    ) -> Result<Ensured, Problem> {
        let arguments = json!({ "target": target, "paths": paths, "timeoutMs": timeout_ms });
        let value = self.call("sync_ensure", arguments).await?;
        Ok(serde_json::from_value(value).unwrap())
    }
}
