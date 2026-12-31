use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

use crate::config::{Config, Mapping};
use crate::daemon::{Daemon, Options};
use crate::git::Repository;
use crate::home::{Home, random_hex};
use crate::mcp;
use crate::protocol::{
    BuildState, CONTROL_PAIRING, CheckoutInfo, Code, DEFAULT_PORT, Explanation, Inbound, OpKind,
    Outbound, PROTOCOL, PathKind, Preview, Problem, Request, Role, Status, SyncState, TargetInfo,
    proof, same_secret,
};
use crate::target::Timing;

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(5);

const USAGE: &str = "\
Usage: rxk <command> [--target <name>] [--json]

  dev                           Run the sync service for this repository
  trust [<checkout>...]         Approve rxk.json, and checkouts that may run its build
  worktree list                 List checkouts with their IDs
  status                        Show the active checkout and verified revision
  switch <checkout> [--dry-run] Switch Studio to a checkout, or preview it
  switch --previous [--dry-run] Switch back to the previous checkout
  switch <checkout> --take-over <token>
                                Also manage the matching scripts that the preview listed
  sync [--wait]                 Reconcile the active checkout
  explain <file>                Show where a file ends up in Studio, or why it does not
  pause | resume | retry        Control syncing
  mcp                           Serve AI agents over stdio; needs a running `rxk dev`
  plugin build [<file>]         Write the Studio plugin (default dist/rxk.rbxmx)
  version

With several targets in rxk.json, commands that change something need --target.
status, worktree list and explain cover every target when it is left out.

Environment: RXK_PORT, RXK_HOME";

enum Failure {
    Usage(String),
    Problem(Box<Problem>),
}

impl From<Problem> for Failure {
    fn from(problem: Problem) -> Self {
        Failure::Problem(Box::new(problem))
    }
}

fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

pub async fn run(arguments: &[String]) -> ExitCode {
    let json = arguments.iter().any(|argument| argument == "--json");
    let mut words: Vec<&str> = arguments
        .iter()
        .map(String::as_str)
        .filter(|argument| *argument != "--json")
        .collect();
    let target = take_target(&mut words);
    let done = match target {
        Ok(target) => dispatch(&words, target, json).await,
        Err(failure) => Err(failure),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("{message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Problem(problem)) => {
            if json {
                say(&serde_json::json!({ "error": *problem }).to_string());
            } else {
                print_problem(&problem);
            }
            ExitCode::FAILURE
        }
    }
}

fn take_target<'a>(words: &mut Vec<&'a str>) -> Result<Option<&'a str>, Failure> {
    let Some(at) = words.iter().position(|word| *word == "--target") else {
        return Ok(None);
    };
    words.remove(at);
    if at < words.len() && !words[at].starts_with('-') {
        Ok(Some(words.remove(at)))
    } else {
        Err(Failure::Usage("--target needs a name from rxk.json".into()))
    }
}

async fn dispatch(words: &[&str], target: Option<&str>, json: bool) -> Result<(), Failure> {
    let request = match words {
        [] | ["help" | "--help" | "-h"] => {
            say(USAGE);
            return Ok(());
        }
        ["version" | "--version"] => {
            say(concat!("rxk ", env!("CARGO_PKG_VERSION")));
            return Ok(());
        }
        ["dev"] => return dev().await,
        ["mcp"] => return Ok(mcp::serve(port()?, Home::from_env()?).await?),
        ["trust", ids @ ..] => return trust(ids).await,
        ["plugin", "build"] => return build_plugin(Path::new("dist/rxk.rbxmx")),
        ["plugin", "build", file] => return build_plugin(Path::new(file)),
        ["worktree", "list"] => Request::WorktreeList,
        ["status"] => Request::Status,
        ["sync"] => Request::Sync { wait: false },
        ["sync", "--wait"] => Request::Sync { wait: true },
        ["pause"] => Request::Pause,
        ["resume"] => Request::Resume,
        ["retry"] => Request::Retry,
        ["switch", options @ ..] => switch_request(options)?,
        ["explain", file] => Request::Explain {
            checkout: String::new(),
            path: here()?.join(file).display().to_string(),
        },
        _ => {
            return Err(Failure::Usage(format!(
                "unknown command: {}",
                words.join(" ")
            )));
        }
    };
    let home = Home::from_env()?;
    let mut client = Client::connect(port()?, &home).await?;
    let covers_all = matches!(
        request,
        Request::Status | Request::WorktreeList | Request::Explain { .. }
    );
    if !covers_all || target.is_some() {
        let request = located(&mut client, target, request).await?;
        let result = client.ask(target, &request).await?;
        if json {
            say(&result.to_string());
        } else {
            print_result(&request, result)?;
        }
        return Ok(());
    }
    let targets = client.targets().await?;
    let first = targets.first().map(|target| target.name.as_str());
    let request = located(&mut client, first, request).await?;
    let mut results = Vec::new();
    for target in &targets {
        results.push(client.ask(Some(&target.name), &request).await?);
    }
    if json {
        let one = results.len() == 1;
        say(&if one {
            results.remove(0)
        } else {
            Value::Array(results)
        }
        .to_string());
        return Ok(());
    }
    for (index, (target, result)) in targets.iter().zip(results).enumerate() {
        if targets.len() > 1 {
            say(&format!(
                "{}{}:",
                if index > 0 { "\n" } else { "" },
                target.name
            ));
        }
        print_result(&request, result)?;
    }
    Ok(())
}

async fn located(
    client: &mut Client,
    target: Option<&str>,
    request: Request,
) -> Result<Request, Problem> {
    let Request::Explain { path, .. } = request else {
        return Ok(request);
    };
    let directory = here()?.display().to_string();
    let found = client.ask(target, &Request::Locate { directory }).await?;
    let checkout: CheckoutInfo = serde_json::from_value(found).map_err(|_| unreadable())?;
    Ok(Request::Explain {
        checkout: checkout.id,
        path,
    })
}

fn switch_request(options: &[&str]) -> Result<Request, Failure> {
    let mut checkout = None;
    let mut previous = false;
    let mut dry_run = false;
    let mut token = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match *option {
            "--previous" => previous = true,
            "--dry-run" => dry_run = true,
            "--take-over" => {
                let given = options.next().filter(|token| !token.starts_with('-'));
                token = Some(given.map(ToString::to_string).ok_or_else(|| {
                    Failure::Usage("--take-over needs the token shown by --dry-run".into())
                })?);
            }
            id if !id.starts_with('-') && checkout.is_none() => checkout = Some(id.to_string()),
            other => return Err(Failure::Usage(format!("unexpected argument: {other}"))),
        }
    }
    if previous == checkout.is_some() {
        return Err(Failure::Usage(
            "switch needs either a checkout ID or --previous".into(),
        ));
    }
    if dry_run && token.is_some() {
        return Err(Failure::Usage(
            "use either --dry-run or --take-over, not both".into(),
        ));
    }
    Ok(if dry_run {
        Request::Preview { checkout }
    } else {
        Request::Switch {
            checkout,
            take_over: token.is_some(),
            token,
        }
    })
}

fn port() -> Result<u16, Failure> {
    match std::env::var("RXK_PORT") {
        Ok(text) => text
            .parse()
            .map_err(|_| Failure::Usage(format!("RXK_PORT is not a port: {text}"))),
        Err(_) => Ok(DEFAULT_PORT),
    }
}

fn here() -> Result<PathBuf, Problem> {
    std::env::current_dir().map_err(|error| Problem::new(Code::Storage, error.to_string()))
}

async fn dev() -> Result<(), Failure> {
    let home = Home::from_env()?;
    let port = port()?;
    let options = Options {
        port,
        timing: Timing::default(),
        announce: say,
    };
    let mut daemon = match Daemon::start(&here()?, home.clone(), options).await {
        Ok(daemon) => daemon,
        Err(problem) if problem.code == Code::AlreadyRunning => {
            return already_running(port, &home, problem).await;
        }
        Err(problem) => return Err(problem.into()),
    };
    say(&format!(
        "rxk {} syncing {} on 127.0.0.1:{}\nrepository   {}\npairing code {} (only for a plugin that is not paired yet)",
        env!("CARGO_PKG_VERSION"),
        names(daemon.config.targets.iter().map(|target| &target.name)),
        daemon.port,
        daemon.repository.key(),
        daemon.pairing_code(),
    ));
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = daemon.finished() => {
            return Err(Problem::new(Code::Storage, "the sync service stopped unexpectedly").into());
        }
    }
    daemon.stop().await;
    Ok(())
}

fn names<'a>(targets: impl Iterator<Item = &'a String>) -> String {
    let quoted: Vec<String> = targets.map(|name| format!("`{name}`")).collect();
    quoted.join(", ")
}

async fn already_running(port: u16, home: &Home, problem: Problem) -> Result<(), Failure> {
    let Ok(mut client) = Client::connect(port, home).await else {
        return Err(problem.into());
    };
    let targets = client.targets().await?;
    say(&format!(
        "rxk is already running on port {port} for {}. Use `rxk worktree list` and `rxk switch`.",
        names(targets.iter().map(|target| &target.name))
    ));
    Ok(())
}

async fn trust(ids: &[&str]) -> Result<(), Failure> {
    let home = Home::from_env()?;
    let repository = Repository::discover(&here()?).await?;
    let config = Config::load(&repository.start)?;
    let mut checkouts = Vec::new();
    if ids.is_empty() {
        checkouts.push(repository.checkout_at(&repository.start).await?);
    }
    for id in ids {
        checkouts.push(repository.checkout(id).await?);
    }
    let mut trust = home.trust()?;
    trust.approve(
        &repository.key(),
        &config,
        checkouts.iter().map(|c| c.id.clone()).collect(),
    );
    home.save_trust(&trust)?;
    for target in &config.targets {
        let place = target.place_id.as_deref().unwrap_or("any place");
        say(&format!("Approved target `{}` ({place})", target.name));
        match &target.mapping {
            Mapping::Project(file) => say(&format!("  mapped by {file}")),
            Mapping::Roots(roots) => {
                for root in roots {
                    say(&format!("  {} -> {}", root.path, root.instance.join(".")));
                }
            }
        }
        for step in &target.steps {
            let command = step.command.join(" ");
            say(&format!("  build {}: {command}", step.name));
        }
    }
    if config.targets.iter().any(|target| !target.steps.is_empty()) {
        for checkout in &checkouts {
            say(&format!(
                "May build: {} {} ({})",
                checkout.id,
                checkout.label(),
                checkout.path.display()
            ));
        }
    }
    Ok(())
}

fn build_plugin(file: &Path) -> Result<(), Failure> {
    let write = || -> std::io::Result<()> {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(file, crate::plugin::build())
    };
    write().map_err(|error| {
        Problem::new(
            Code::Storage,
            format!("cannot write {}: {error}", file.display()),
        )
    })?;
    say(&format!("Wrote {}", file.display()));
    Ok(())
}

pub struct Client {
    socket: WebSocketStream<TcpStream>,
}

impl Client {
    pub async fn connect(port: u16, home: &Home) -> Result<Client, Problem> {
        let not_running = || {
            Problem::new(
                Code::NotRunning,
                format!("rxk is not running on port {port}"),
            )
            .with_action("Start it with `rxk dev`.")
        };
        let trust = home.existing_trust()?.ok_or_else(not_running)?;
        let connect = async {
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
            let url = format!("ws://127.0.0.1:{port}/");
            Some(client_async(url, stream).await.ok()?.0)
        };
        let socket = tokio::time::timeout(HANDSHAKE_LIMIT, connect)
            .await
            .ok()
            .flatten()
            .ok_or_else(not_running)?;
        let mut client = Client { socket };
        let nonce = random_hex(32);
        client
            .send(&Inbound::Hello {
                protocol: PROTOCOL,
                role: Role::Cli,
                nonce: nonce.clone(),
                pairing: Some(CONTROL_PAIRING.into()),
            })
            .await?;
        let challenge = match client.receive().await? {
            Outbound::Challenge { nonce, .. } => nonce,
            Outbound::Rejected { problem } => return Err(problem),
            _ => return Err(lost()),
        };
        client
            .send(&Inbound::Auth {
                proof: proof("cli", &trust.control_token, &nonce, &challenge),
                session: None,
                digests: Vec::new(),
            })
            .await?;
        match client.receive().await? {
            Outbound::Welcome { proof: offered, .. } => {
                let expected = proof("daemon", &trust.control_token, &nonce, &challenge);
                if same_secret(&offered, &expected) {
                    Ok(client)
                } else {
                    Err(Problem::new(
                        Code::Auth,
                        format!("the service on port {port} is not this user's rxk"),
                    ))
                }
            }
            Outbound::Rejected { problem } => Err(problem),
            _ => Err(lost()),
        }
    }

    pub async fn targets(&mut self) -> Result<Vec<TargetInfo>, Problem> {
        let targets = self.ask(None, &Request::Targets).await?;
        serde_json::from_value(targets).map_err(|_| unreadable())
    }

    pub async fn ask(&mut self, target: Option<&str>, request: &Request) -> Result<Value, Problem> {
        let id = random_hex(4);
        self.send(&Inbound::Request {
            id: id.clone(),
            target: target.map(String::from),
            request: request.clone(),
        })
        .await?;
        loop {
            match self.receive().await? {
                Outbound::Response {
                    id: answered,
                    result,
                    error,
                } if answered == id => {
                    return match error {
                        Some(problem) => Err(problem),
                        None => Ok(result.unwrap_or_default()),
                    };
                }
                Outbound::Rejected { problem } => return Err(problem),
                _ => {}
            }
        }
    }

    async fn send(&mut self, message: &Inbound) -> Result<(), Problem> {
        let text = serde_json::to_string(message).expect("messages serialise");
        self.socket
            .send(Message::text(text))
            .await
            .map_err(|_| lost())
    }

    async fn receive(&mut self) -> Result<Outbound, Problem> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    return serde_json::from_str(&text).map_err(|_| lost());
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return Err(lost()),
            }
        }
    }
}

pub fn unreadable() -> Problem {
    Problem::new(Code::Protocol, "rxk sent an unreadable answer")
}

fn lost() -> Problem {
    Problem::new(Code::Disconnected, "the connection to rxk was lost")
}

fn print_problem(problem: &Problem) {
    eprintln!("error: {}", problem.message);
    for path in problem.paths.iter().take(20) {
        eprintln!("  {path}");
    }
    if let Some(preview) = &problem.preview {
        eprint!("{}", describe_preview(preview));
    }
    if let Some(action) = &problem.action {
        eprintln!("{action}");
    }
}

fn print_result(request: &Request, result: Value) -> Result<(), Problem> {
    let unreadable = |_| unreadable();
    match request {
        Request::WorktreeList => {
            let worktrees: Vec<CheckoutInfo> =
                serde_json::from_value(result).map_err(unreadable)?;
            for worktree in worktrees {
                say(&describe_checkout(&worktree));
            }
        }
        Request::Preview { .. } => {
            let preview: Preview = serde_json::from_value(result).map_err(unreadable)?;
            say(describe_preview(&preview).trim_end());
        }
        Request::Explain { .. } => {
            let explanation: Explanation = serde_json::from_value(result).map_err(unreadable)?;
            say(&describe_explanation(&explanation));
        }
        _ => {
            let status: Status = serde_json::from_value(result).map_err(unreadable)?;
            say(&describe_status(&status));
        }
    }
    Ok(())
}

fn describe_checkout(checkout: &CheckoutInfo) -> String {
    let marker = match (checkout.active, checkout.previous) {
        (true, _) => "active",
        (_, true) => "previous",
        _ => "",
    };
    let dirty = match checkout.dirty {
        Some(true) => "dirty",
        Some(false) => "clean",
        None => "?",
    };
    let build = match checkout.build.state {
        BuildState::Unknown => "",
        BuildState::Untrusted => "build untrusted",
        BuildState::Building => "building",
        BuildState::Succeeded => "build ok",
        BuildState::Failed => "build failed",
    };
    format!(
        "{}  {:<8}  {:<5}  {}  {}  {build}",
        checkout.id, marker, dirty, checkout.label, checkout.path
    )
    .trim_end()
    .to_string()
}

fn describe_preview(preview: &Preview) -> String {
    let from = preview.from.as_ref().map_or("nothing", |c| &c.label);
    let mut text = format!(
        "{from} -> {}: {} create, {} update, {} remove, {} unchanged\n",
        preview.to.label, preview.create, preview.update, preview.remove, preview.unchanged
    );
    if preview.replace > 0 {
        text += &format!(
            "{} (^) change class and keep their children\n",
            preview.replace
        );
    }
    for change in &preview.changes {
        let mark = match change.kind {
            OpKind::Create => '+',
            OpKind::Update => '~',
            OpKind::Replace => '^',
            OpKind::Remove => '-',
        };
        text += &format!("  {mark} {}\n", change.path);
    }
    if preview.hidden_changes > 0 {
        text += &format!("  ... and {} more\n", preview.hidden_changes);
    }
    for conflict in &preview.conflicts {
        text += &format!("  ! {conflict}\n");
    }
    for path in &preview.matching_paths {
        text += &format!("  = {path}\n");
    }
    let hidden = preview.matching - preview.matching_paths.len();
    if hidden > 0 {
        text += &format!("  ... and {hidden} more\n");
    }
    for notice in &preview.notices {
        text += &format!("note: {notice}\n");
    }
    if preview.matching > 0 {
        text += &format!(
            "{} (=) already in Studio and identical, but not managed by rxk\n",
            preview.matching
        );
        if preview.conflicts.is_empty() {
            text += &format!(
                "To take them over: rxk switch {} --take-over {}\n",
                preview.to.id, preview.token
            );
        }
    }
    text
}

fn describe_explanation(explanation: &Explanation) -> String {
    let trace = &explanation.trace;
    let kind = match trace.kind {
        PathKind::Output => "synced",
        PathKind::Removed => "synced, but the file is gone",
        PathKind::BuildInput => "build input",
        PathKind::NotSynced => "not synced",
    };
    let mut text = format!("{kind}: {}", trace.path);
    if let Some(note) = &trace.note {
        text += &format!("\n  {note}");
    }
    if let Some(package) = &explanation.package {
        text += &format!("\n  package   {package}");
    }
    for instance in &trace.instances {
        text += &format!("\n  instance  {instance}");
    }
    let place = explanation.place_id.as_deref().unwrap_or("any");
    text += &format!(
        "\n  place     {place}, {}",
        describe_state(explanation.state)
    );
    if !explanation.active {
        text += "\n  Studio shows another checkout, so this file is not in it";
    }
    text
}

fn describe_state(state: SyncState) -> &'static str {
    match state {
        SyncState::Disconnected => "disconnected",
        SyncState::Unbound => "waiting for a window to be chosen",
        SyncState::Paused => "paused",
        SyncState::Playtest => "waiting for the playtest to end",
        SyncState::Idle => "no checkout selected",
        SyncState::Recovering => "recovering",
        SyncState::Syncing => "syncing",
        SyncState::Switching => "switching",
        SyncState::Blocked => "blocked",
        SyncState::Verified => "verified",
    }
}

fn describe_status(status: &Status) -> String {
    let checkout = |reference: &Option<crate::protocol::CheckoutRef>| {
        reference
            .as_ref()
            .map_or("none".into(), |c| format!("{} ({})", c.label, c.id))
    };
    let mut text = format!(
        "state     {}\nplace     {}\nactive    {}\nprevious  {}\nrevision  {}",
        describe_state(status.state),
        status.place.as_deref().unwrap_or("not connected"),
        checkout(&status.active),
        checkout(&status.previous),
        status.revision
    );
    if let Some(problem) = &status.problem {
        text += &format!("\nproblem   {}", problem.message);
        if let Some(action) = &problem.action {
            text += &format!("\n          {action}");
        }
    }
    for notice in &status.notices {
        text += &format!("\nnote      {notice}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_arguments_require_one_destination() {
        assert!(switch_request(&[]).is_err());
        assert!(switch_request(&["wt-1", "--previous"]).is_err());
        assert!(switch_request(&["wt-1", "wt-2"]).is_err());
        assert!(switch_request(&["--force"]).is_err());
        assert!(matches!(
            switch_request(&["wt-1", "--dry-run"]),
            Ok(Request::Preview { checkout: Some(_) })
        ));
        assert!(switch_request(&["wt-1", "--take-over"]).is_err());
        assert!(switch_request(&["wt-1", "--take-over", "--dry-run"]).is_err());
        assert!(switch_request(&["wt-1", "--take-over", "abc", "--dry-run"]).is_err());
        assert!(matches!(
            switch_request(&["wt-1", "--take-over", "abc"]),
            Ok(Request::Switch { token: Some(token), take_over: true, .. }) if token == "abc"
        ));
        assert!(matches!(
            switch_request(&["--previous"]),
            Ok(Request::Switch { checkout: None, .. })
        ));
    }
}
