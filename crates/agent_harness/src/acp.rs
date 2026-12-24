//! A generic [Agent Client Protocol](https://agentclientprotocol.com) harness.
//!
//! Wu ships no ACP support of its own, but a handful of agents already speak
//! ACP over newline-delimited JSON-RPC on stdio (`dsh-acp` for DeepSeek,
//! `pi-acp` for Pi). This module drives any such agent and translates its
//! `session/update` notifications into Wu's [`AgentEvent`] stream.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use i18n::t;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use crate::jsonrpc::{Incoming, RpcClient};
use crate::process::{Child, Stdio};
use crate::proto::*;
use crate::{EventSender, Harness, HarnessError, RunRequest, send_event as send};

#[path = "acp_pi.rs"]
mod acp_pi;

use acp_pi::{git_identity_env, pi_error_message, prepare_pi_home};

pub use acp_pi::{pi_has_usable_credentials, resync_pi_from_global};

const ACP_PROTOCOL_VERSION: i64 = 1;

// Pi exposes its thinking effort as `off|minimal|low|medium|high`. Wu's slider
// cannot express `off`, so leaving it out keeps every position an explicit
// effort the agent understands.
const PI_REASONING_LEVELS: &[ReasoningLevel] = &[
    ReasoningLevel::Minimal,
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
];

// ACP config option ids that pi-acp understands for `session/set_config_option`.
const PI_MODEL_CONFIG_ID: &str = "model";
const PI_THINKING_CONFIG_ID: &str = "thought_level";

struct AcpPreset {
    id: HarnessId,
    display_name: &'static str,
    /// Executable searched in the bundled `agents` directories and on `PATH`.
    program: &'static str,
    /// Optional JS entrypoint (relative to the agent directory) for agents that
    /// are launched through a bundled Node runtime instead of a native binary.
    js_entry: Option<&'static str>,
    /// Optional flag for an isolated per-agent data directory (plugins, config).
    data_dir_flag: Option<&'static str>,
    fallback_models: &'static [(&'static str, &'static str)],
}

pub struct AcpHarness {
    preset: AcpPreset,
    program_override: Option<PathBuf>,
    interrupt_grace: Duration,
    kill_grace: Duration,
}

#[derive(Clone)]
struct Launch {
    program: PathBuf,
    args: Vec<String>,
    /// Directory the bundled agent runtime lives in; it owns `node_modules`,
    /// the agent's own data directory and anything else shipped beside them.
    agent_dir: PathBuf,
    /// Directories prepended to PATH for the child: the bundled runtime's own
    /// directory (so npm shims find our `node`) and `node_modules/.bin`.
    path_prepend: Vec<PathBuf>,
}

impl AcpHarness {
    fn new(preset: AcpPreset) -> Self {
        Self {
            preset,
            program_override: None,
            interrupt_grace: Duration::from_secs(2),
            kill_grace: Duration::from_secs(3),
        }
    }

    pub fn deepseek() -> Self {
        Self::new(AcpPreset {
            id: HarnessId::Dsh,
            display_name: "DeepSeek",
            program: "dsh-acp",
            js_entry: None,
            data_dir_flag: Some("--data-dir"),
            fallback_models: &[("deepseek-flash", "DeepSeek Flash")],
        })
    }

    pub fn pi() -> Self {
        Self::new(AcpPreset {
            id: HarnessId::Pi,
            display_name: "Pi",
            program: "node",
            js_entry: Some("node_modules/pi-acp/dist/index.js"),
            data_dir_flag: None,
            fallback_models: &[("pi", "Pi")],
        })
    }

    pub fn with_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.program_override = Some(path.into());
        self
    }

    /// `project_roots` are the folders the session works in. Search them after
    /// every location a release ships a runtime in, so an executable that was
    /// copied out of its bundle still finds the checkout the project lives in.
    fn resolve_launch(&self, project_roots: &[PathBuf]) -> Result<Launch, HarnessError> {
        if let Some(path) = &self.program_override {
            return self.build_launch(path.clone(), &bundled_dirs(project_roots));
        }
        if let Some(launch) = remembered_launch(self.preset.id) {
            return Ok(launch);
        }
        let dirs = bundled_dirs(project_roots);
        let found = find_program(self.preset.program, &dirs).ok_or_else(|| {
            self.unresolved_agent_error(&bundled_program_file(self.preset.program), &dirs)
        })?;
        let launch = self.build_launch(found, &dirs)?;
        remember_launch(self.preset.id, &launch);
        Ok(launch)
    }

    /// A bundled runtime that lacks one of its files is a partial install or a
    /// checkout that never ran `npm install`, so name the missing file. Only a
    /// machine with no agent directory at all gets the plain "not available",
    /// which now lists the folders that were tried so the user can tell where a
    /// runtime belongs.
    fn unresolved_agent_error(&self, missing: &str, dirs: &[PathBuf]) -> HarnessError {
        match dirs.iter().find(|dir| dir.join("node_modules").is_dir()) {
            Some(dir) => HarnessError::AgentIncomplete(format!(
                "{}: {missing} is missing from {}",
                self.preset.display_name,
                dir.display()
            )),
            None => HarnessError::agent_missing(self.preset.id, &searched(missing, dirs)),
        }
    }

    fn build_launch(&self, program: PathBuf, dirs: &[PathBuf]) -> Result<Launch, HarnessError> {
        let mut args: Vec<String> = Vec::new();
        let mut agent_dir = program
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        if let Some(entry) = self.preset.js_entry {
            agent_dir = self.agent_dir_for_entry(&program, entry, dirs)?;
            args.push(agent_dir.join(entry).to_string_lossy().into_owned());
        }
        self.push_data_dir(&mut args)?;
        let bin = agent_dir.join("node_modules").join(".bin");
        // npm's POSIX shims exec `node` from PATH, so the bundled node next to
        // them has to come first for the runtime to be used even on machines
        // without a system Node install.
        let mut path_prepend = vec![agent_dir.clone()];
        if bin.is_dir() {
            path_prepend.push(bin);
        }
        Ok(Launch {
            program,
            args,
            agent_dir,
            path_prepend,
        })
    }

    /// The directory that holds the JS entrypoint, which is the one with
    /// `node_modules` in it. A bundled `node` lives right next to those, but a
    /// Node runtime picked up from `PATH` (distro package, Homebrew) does not,
    /// so the bundled agent directories are searched as a fallback.
    fn agent_dir_for_entry(
        &self,
        program: &Path,
        entry: &str,
        dirs: &[PathBuf],
    ) -> Result<PathBuf, HarnessError> {
        let parent = program.parent().unwrap_or_else(|| Path::new("."));
        if parent.join(entry).is_file() {
            return Ok(parent.to_path_buf());
        }
        dirs.iter()
            .find(|dir| dir.join(entry).is_file())
            .cloned()
            .ok_or_else(|| self.unresolved_agent_error(entry, dirs))
    }

    /// Point the agent at an isolated data directory inside Wu's own folder so
    /// its plugins, credentials and session state never touch the machine's
    /// globally installed agent.
    fn push_data_dir(&self, args: &mut Vec<String>) -> Result<(), HarnessError> {
        let Some(flag) = self.preset.data_dir_flag else {
            return Ok(());
        };
        let dir = paths::agents_data_dir().join("deepseek");
        std::fs::create_dir_all(&dir)?;
        args.push(flag.to_owned());
        args.push(dir.to_string_lossy().into_owned());
        Ok(())
    }
}

#[async_trait]
impl Harness for AcpHarness {
    fn id(&self) -> HarnessId {
        self.preset.id
    }

    fn display_name(&self) -> &str {
        self.preset.display_name
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        if self.preset.id == HarnessId::Pi {
            PI_REASONING_LEVELS
        } else {
            &[]
        }
    }

    fn installed(&self) -> bool {
        self.resolve_launch(&[]).is_ok()
    }

    fn executable_path(&self) -> Option<PathBuf> {
        self.resolve_launch(&[]).ok().map(|launch| launch.program)
    }

    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        self.models_in(Path::new("")).await
    }

    async fn models_in(&self, cwd: &Path) -> Result<Vec<Model>, HarnessError> {
        if self.preset.id == HarnessId::Pi {
            if let Some(models) = self.pi_models(&session_roots(cwd)) {
                return Ok(models);
            }
        }
        Ok(self.fallback_models())
    }

    /// Pi's catalogue comes from `models.json`, which cc-switch rewrites while
    /// Wu is running, so the picker has to re-read it rather than cache forever.
    fn models_follow_config_file(&self) -> bool {
        self.preset.id == HarnessId::Pi
    }

    fn fallback_models(&self) -> Vec<Model> {
        self.preset
            .fallback_models
            .iter()
            .map(|(id, label)| Model {
                id: (*id).to_owned(),
                label: (*label).to_owned(),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
            })
            .collect()
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: crate::RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        if request.resume.is_none() && request.fork.is_some() {
            return Err(HarnessError::Protocol(
                "Native session forks are not supported by this ACP agent".into(),
            ));
        }
        let launch = self.resolve_launch(&session_roots(Path::new(&request.cwd)))?;
        let (event_tx, events) = crate::event_stream();
        let harness_id = self.preset.id;
        let interrupt_grace = self.interrupt_grace;
        let kill_grace = self.kill_grace;
        tokio::spawn(async move {
            drive(
                launch,
                request,
                controls,
                event_tx,
                harness_id,
                interrupt_grace,
                kill_grace,
            )
            .await;
        });
        Ok(events)
    }
}

impl AcpHarness {
    /// Enumerate the models the bundled Pi agent can select, read from the same
    /// `models.json` cc-switch writes for Pi (mirrored into the isolated home by
    /// `prepare_pi_home`), so the picker follows whatever the user configures
    /// there. Providers without a credential are skipped — Pi cannot use them.
    fn pi_models(&self, project_roots: &[PathBuf]) -> Option<Vec<Model>> {
        let launch = self.resolve_launch(project_roots).ok()?;
        let (_home, agent_dir) = prepare_pi_home(&launch.program, &launch.agent_dir)?;
        let mut models = Vec::new();
        let mut seen = HashSet::new();

        let json = read_json(&agent_dir.join("models.json"))?;
        for (provider, entry) in acp_pi::credentialed_providers(&json) {
            for model in entry
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(model_id) = model
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                else {
                    continue;
                };
                let id = format!("{provider}/{model_id}");
                if !seen.insert(id.clone()) {
                    continue;
                }
                let name = model
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(model_id);
                models.push(Model {
                    id,
                    label: format!("{provider}/{name}"),
                    description: None,
                    reasoning_levels: PI_REASONING_LEVELS.to_vec(),
                    options: Vec::new(),
                });
            }
        }

        (!models.is_empty()).then_some(models)
    }
}

fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

fn pi_thinking_value(level: ReasoningLevel) -> &'static str {
    match level {
        ReasoningLevel::Minimal => "minimal",
        ReasoningLevel::Low => "low",
        ReasoningLevel::Medium => "medium",
        ReasoningLevel::High => "high",
        _ => "high",
    }
}

fn pi_config_options(
    model: Option<&str>,
    reasoning: Option<ReasoningLevel>,
) -> impl Iterator<Item = (&'static str, &str)> {
    // Legacy fallback ids are not real Pi models.
    model
        .filter(|model| model.contains('/'))
        .map(|model| (PI_MODEL_CONFIG_ID, model))
        .into_iter()
        .chain(reasoning.map(|level| (PI_THINKING_CONFIG_ID, pi_thinking_value(level))))
}

async fn drive(
    launch: Launch,
    request: RunRequest,
    controls: crate::RunControls,
    events: EventSender,
    harness_id: HarnessId,
    interrupt_grace: Duration,
    kill_grace: Duration,
) {
    let interrupt = controls.interrupt.clone();
    if let Err(error) = drive_inner(
        launch,
        request,
        controls,
        &events,
        harness_id,
        interrupt_grace,
        kill_grace,
    )
    .await
    {
        let interrupted = interrupt.is_cancelled();
        let message = (!interrupted).then(|| error.to_string());
        if let Some(message) = &message {
            send(
                &events,
                AgentEvent::Error {
                    message: message.clone(),
                },
            )
            .await;
        }
        send(
            &events,
            AgentEvent::Done {
                status: if interrupted {
                    DoneStatus::Interrupted
                } else {
                    DoneStatus::Errored
                },
                result: None,
                error: message,
                session_id: None,
            },
        )
        .await;
    }
}


async fn drive_inner(
    launch: Launch,
    request: RunRequest,
    controls: crate::RunControls,
    events: &EventSender,
    harness_id: HarnessId,
    interrupt_grace: Duration,
    kill_grace: Duration,
) -> Result<(), HarnessError> {
    let cwd = resolve_cwd(&request.cwd)?;

    let mut command = crate::process::command(&launch.program);
    command
        .args(&launch.args)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    crate::compose_path(
        command.as_std_mut(),
        launch.path_prepend.iter().map(PathBuf::as_path),
    );
    // The in-app setting outranks an inherited DEEPSEEK_API_KEY. When it is empty the
    // child keeps the environment it inherited, so scripted runs still work and
    // dsh-acp's own --api-key flag stays available.
    if harness_id == HarnessId::Dsh
        && let Some(api_key) = request
            .deepseek_api_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
    {
        command.env("DEEPSEEK_API_KEY", api_key);
    }
    // pi-acp resolves the `pi` executable itself; give it an absolute path so it
    // works when `pi` lives in our bundled node_modules instead of the machine.
    if harness_id == HarnessId::Pi {
        let bin = launch.agent_dir.join("node_modules").join(".bin");
        let candidate = if cfg!(windows) {
            bin.join("pi.cmd")
        } else {
            bin.join("pi")
        };
        if candidate.is_file() {
            command.env("PI_ACP_PI_COMMAND", candidate);
        }
    }
    // `pi` and `pi-acp` persist session maps, trust state and credentials under
    // `$HOME/.pi`. Point them at a private home inside Wu's own data directory so
    // they never write into (or read plugin state from) the machine-wide install,
    // and so the sandboxed app never has to touch the user's real home.
    let pi_home = if harness_id == HarnessId::Pi {
        Some(
            prepare_pi_home(&launch.program, &launch.agent_dir).ok_or_else(|| {
                HarnessError::Protocol("Could not prepare isolated Pi home".into())
            })?,
        )
    } else {
        None
    };
    if let Some((home, agent_dir)) = &pi_home {
        command
            .env("USERPROFILE", home.as_os_str())
            .env("HOME", home.as_os_str())
            .env("PI_CODING_AGENT_DIR", agent_dir.as_os_str());
        for (variable, value) in git_identity_env() {
            command.env(variable, value);
        }
    }
    let mut child: Child = command.spawn().map_err(|error| {
        HarnessError::NotInstalled(format!("{} ({error})", launch.program.display()))
    })?;

    let approval_lifetime = controls.interrupt.child_token();
    let result = drive_session(
        &mut child,
        &cwd,
        &request,
        &controls,
        &approval_lifetime,
        events,
        harness_id,
    )
    .await;
    approval_lifetime.cancel();
    if !matches!(
        tokio::time::timeout(interrupt_grace, child.wait()).await,
        Ok(Ok(_))
    ) {
        crate::shutdown_child(&mut child, kill_grace).await;
    }
    let (mut final_status, mut final_error, session_id, saw_output) = result?;

    // Pi reports a failed model call as `end_turn` over ACP and never forwards
    // the error text (it may even stream retry notices as normal text), so the
    // turn would otherwise look like a successful reply. The native transcript
    // still records the truth, so consult it and surface the real cause.
    if matches!(final_status, DoneStatus::Completed) {
        if let Some(detail) = pi_error_message(
            pi_home.as_ref().map(|(_, agent_dir)| agent_dir.as_path()),
            &session_id,
        ) {
            final_status = DoneStatus::Errored;
            final_error = Some(t!("The model request failed: {detail}", detail = detail).to_string());
        } else if !saw_output {
            final_status = DoneStatus::Errored;
            final_error = Some(
                t!("The agent finished without returning any output. The model request may have failed (invalid API key, expired key, or network error).")
                    .to_string(),
            );
        }
    }

    send(
        events,
        AgentEvent::Done {
            status: final_status,
            result: None,
            error: final_error,
            session_id: Some(session_id),
        },
    )
    .await;

    Ok(())
}

async fn drive_session(
    child: &mut Child,
    cwd: &Path,
    request: &RunRequest,
    controls: &crate::RunControls,
    approval_lifetime: &crate::CancellationToken,
    events: &EventSender,
    harness_id: HarnessId,
) -> Result<(DoneStatus, Option<String>, String, bool), HarnessError> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| HarnessError::Protocol("agent stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HarnessError::Protocol("agent stdout unavailable".into()))?;
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log::debug!(target: "agent_harness::acp", "{line}");
            }
        });
    }

    let (client, incoming) = RpcClient::new(stdin, stdout);
    let mut setup = AcpSetup {
        client,
        incoming,
        controls,
        approval_lifetime,
        events,
    };

    let init = setup
        .request(
            "initialize",
            json!({
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false
                },
                "clientInfo": {"name": "IDE", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
    tracing::debug!(target: "agent_harness::acp", "initialize: {init}");

    let new_params = json!({"cwd": cwd.to_string_lossy(), "mcpServers": &request.mcp_servers});
    let mut loaded_id = None;
    let session = if let Some(previous) = request.resume.as_deref() {
        let mut params = new_params.clone();
        params["sessionId"] = json!(previous);
        match setup.request("session/load", params).await {
            Ok(loaded) => {
                loaded_id = Some(previous);
                loaded
            }
            Err(error) if controls.interrupt.is_cancelled() => return Err(error),
            Err(error) => {
                log::debug!(target: "agent_harness::acp", "session/load failed, starting a new session: {error}");
                setup.request("session/new", new_params).await?
            }
        }
    } else {
        setup.request("session/new", new_params).await?
    };
    let session_id = session
        .get("sessionId")
        .and_then(Value::as_str)
        .or(loaded_id)
        .map(str::to_owned)
        .ok_or_else(|| HarnessError::Protocol("agent did not return a sessionId".into()))?;

    if harness_id == HarnessId::Pi {
        for (config_id, value) in pi_config_options(request.model.as_deref(), request.reasoning) {
            setup
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": config_id, "value": value}),
                )
                .await?;
        }
    }

    let AcpSetup {
        client,
        mut incoming,
        ..
    } = setup;
    let assistant_message_id = uuid::Uuid::new_v4().to_string();
    send(
        events,
        AgentEvent::SessionStarted {
            harness: harness_id,
            model: request.model.clone().unwrap_or_default(),
            tools: Vec::new(),
            cwd: cwd.to_string_lossy().into_owned(),
            session_id: session_id.clone(),
            assistant_message_id,
        },
    )
    .await;

    let prompt = prompt_blocks(request, &init).await?;
    let mut prompt_future = client.request_now(
        "session/prompt",
        json!({ "sessionId": session_id, "prompt": prompt }),
    );
    let mut saw_output = false;

    let (final_status, final_error) = loop {
        tokio::select! {
            biased;
            _ = controls.interrupt.cancelled() => {
                client.notify("session/cancel", Some(json!({ "sessionId": session_id })));
                break (DoneStatus::Interrupted, None);
            }
            result = &mut prompt_future => {
                // The JSON-RPC reader enqueues notifications before resolving the
                // response. Preserve all deltas that arrived before completion.
                while let Ok(message) = incoming.try_recv() {
                    if let Incoming::Notification { method, params } = message
                        && method == "session/update"
                        && handle_update(&params, events).await
                    {
                        saw_output = true;
                    }
                }
                break match result {
                    Ok(value) => match value.get("stopReason").and_then(Value::as_str) {
                        Some("cancelled") => (DoneStatus::Interrupted, None),
                        Some("refusal") => (DoneStatus::Errored, Some(t!("The agent refused the request.").to_string())),
                        _ => (DoneStatus::Completed, None),
                    },
                    Err(error) => (DoneStatus::Errored, Some(error.to_string())),
                };
            }
            message = incoming.recv() => {
                match message {
                    Some(Incoming::Notification { method, params }) => {
                        if method == "session/update" && handle_update(&params, events).await {
                            saw_output = true;
                        }
                    }
                    Some(Incoming::Request { id, method, params }) => {
                        handle_request(&client, &id, &method, &params, controls, approval_lifetime);
                    }
                    Some(Incoming::Eof) | None => {
                        break (DoneStatus::Errored, Some(t!("The agent exited before finishing.").to_string()));
                    }
                }
            }
        }
    };

    Ok::<_, HarnessError>((final_status, final_error, session_id, saw_output))
}

fn resolve_cwd(cwd: &str) -> Result<PathBuf, HarnessError> {
    if cwd.is_empty() {
        return Ok(crate::executable::scratch_dir());
    }
    let path = PathBuf::from(cwd);
    if !path.is_dir() {
        return Err(HarnessError::Protocol(format!(
            "project folder not found: {cwd}"
        )));
    }
    Ok(path)
}

/// The folders a run works in, searched for a bundled agent runtime. A turn
/// knows its project even when the process does not: an executable copied out
/// of its bundle can be started anywhere, but the project it opens may be a
/// checkout that carries `crates/wu/resources/agents`.
fn session_roots(cwd: &Path) -> Vec<PathBuf> {
    if cwd.as_os_str().is_empty() {
        Vec::new()
    } else {
        vec![cwd.to_path_buf()]
    }
}

struct AcpSetup<'a> {
    client: RpcClient,
    incoming: mpsc::Receiver<Incoming>,
    controls: &'a crate::RunControls,
    approval_lifetime: &'a crate::CancellationToken,
    events: &'a EventSender,
}

impl AcpSetup<'_> {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, HarnessError> {
        let mut response = self.client.request_now(method, params);
        loop {
            let message = tokio::select! {
                biased;
                _ = self.controls.interrupt.cancelled() => return Err(HarnessError::Protocol("ACP setup interrupted".into())),
                result = &mut response => {
                    while let Ok(message) = self.incoming.try_recv() {
                        self.handle_message(message).await;
                    }
                    return result;
                }
                message = self.incoming.recv() => message.ok_or_else(|| HarnessError::Protocol("ACP setup: agent exited before responding".into()))?,
            };
            self.handle_message(message).await;
        }
    }

    async fn handle_message(&self, message: Incoming) {
        match message {
            // The IDE owns conversation history; only retain live configuration.
            Incoming::Notification { method, params }
                if method == "session/update"
                    && params
                        .pointer("/update/sessionUpdate")
                        .and_then(Value::as_str)
                        == Some("available_commands_update") =>
            {
                handle_update(&params, self.events).await;
            }
            Incoming::Request { id, method, params } => {
                handle_request(
                    &self.client,
                    &id,
                    &method,
                    &params,
                    self.controls,
                    self.approval_lifetime,
                );
            }
            _ => {}
        }
    }
}

async fn prompt_blocks(request: &RunRequest, init: &Value) -> Result<Vec<Value>, HarnessError> {
    use base64::Engine as _;
    let mut blocks = vec![json!({"type": "text", "text": request.prompt})];
    if !request.attachments.is_empty()
        && init
            .pointer("/agentCapabilities/promptCapabilities/image")
            .and_then(Value::as_bool)
            != Some(true)
    {
        return Err(HarnessError::Protocol(
            t!("This agent does not support image attachments.").to_string(),
        ));
    }
    for path in &request.attachments {
        let bytes = crate::read_inline_image(path).await?.ok_or_else(|| {
            HarnessError::Protocol(
                t!("Image attachment exceeds 5 MB: {path}", path = path).to_string(),
            )
        })?;
        let media_type = crate::image_media_type(Path::new(path), &bytes).ok_or_else(|| {
            HarnessError::Protocol(
                t!("Unsupported image attachment: {path}", path = path).to_string(),
            )
        })?;
        blocks.push(json!({
            "type": "image",
            "mimeType": media_type,
            "data": base64::engine::general_purpose::STANDARD.encode(bytes),
        }));
    }
    Ok(blocks)
}

fn handle_request(
    client: &RpcClient,
    id: &Value,
    method: &str,
    params: &Value,
    controls: &crate::RunControls,
    approval_lifetime: &crate::CancellationToken,
) {
    match method {
        "session/request_permission" => {
            let mode = *controls.permission.borrow();
            if matches!(mode, PermissionMode::FullAccess | PermissionMode::DontAsk) {
                client.respond(
                    id,
                    permission_response(mode == PermissionMode::FullAccess, params),
                );
                return;
            }
            // An explicit ACP permission request is not an operation the agent
            // already approved itself. Use the same approval UI as Codex.
            let tool = params.get("toolCall").unwrap_or(&Value::Null);
            let title = tool.get("title").and_then(Value::as_str).unwrap_or("tool");
            let question = crate::tool_permission_prompt(title, &map_tool_call(tool));
            let question_id = question.id.clone();
            let answers = (controls.request_input)(vec![question]);
            let client = client.clone();
            let id = id.clone();
            let params = params.clone();
            let cancel = approval_lifetime.clone();
            tokio::spawn(async move {
                let allowed = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => false,
                    result = answers => result.is_ok_and(|answers| crate::permission_granted(&question_id, &answers)),
                };
                client.respond(&id, permission_response(allowed, &params));
            });
        }
        "fs/read_text_file" | "fs/write_text_file" | "terminal/create" | "terminal/output"
        | "terminal/wait_for_exit" | "terminal/kill" | "terminal/release" => {
            client.respond_error(id, -32601, "This client does not provide filesystem or terminal delegation.");
        }
        _ => {
            client.respond_error(id, -32601, "method not supported by this client");
        }
    }
}

fn permission_response(allow: bool, params: &Value) -> Value {
    // Never persist a one-time approval or choose an unknown first option.
    let kind = if allow { "allow_once" } else { "reject_once" };
    let selected = params
        .get("options")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find_map(|option| {
                (option.get("kind").and_then(Value::as_str) == Some(kind))
                    .then(|| option.get("optionId").and_then(Value::as_str))
                    .flatten()
            })
        });
    match selected {
        Some(option_id) => json!({
            "outcome": { "outcome": "selected", "optionId": option_id }
        }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    }
}

async fn handle_update(params: &Value, events: &EventSender) -> bool {
    let Some(update) = params.get("update") else {
        return false;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut produced = false;
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = content_text(update.get("content")) {
                if !text.trim().is_empty() {
                    produced = true;
                }
                send(events, AgentEvent::TextDelta { text }).await;
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = content_text(update.get("content")) {
                send(events, AgentEvent::ReasoningDelta { text }).await;
            }
        }
        "tool_call" => {
            if let Some(id) = update.get("toolCallId").and_then(Value::as_str) {
                produced = true;
                let call = map_tool_call(update);
                send(
                    events,
                    AgentEvent::ToolCall {
                        id: id.to_owned(),
                        call,
                    },
                )
                .await;
            }
        }
        "tool_call_update" => {
            let status = update.get("status").and_then(Value::as_str);
            if matches!(status, Some("completed") | Some("failed"))
                && let Some(id) = update.get("toolCallId").and_then(Value::as_str)
            {
                produced = true;
                let is_error = status == Some("failed");
                let output = content_text(update.get("content"));
                send(
                    events,
                    AgentEvent::ToolResult {
                        id: id.to_owned(),
                        is_error,
                        output,
                        diff: None,
                    },
                )
                .await;
            }
        }
        "plan" => {
            produced = true;
            let items = map_plan(update);
            send(
                events,
                AgentEvent::ToolCall {
                    id: LIVE_PLAN_TOOL_ID.to_owned(),
                    call: ToolCall::Todo { items },
                },
            )
            .await;
        }
        "available_commands_update" => {
            send(
                events,
                AgentEvent::AvailableCommands {
                    commands: map_commands(update),
                },
            )
            .await;
        }
        "usage_update" => {
            let tokens = update.get("used").and_then(Value::as_u64);
            let window = update.get("size").and_then(Value::as_u64);
            send(events, AgentEvent::ContextUsage { tokens, window }).await;
        }
        _ => {}
    }
    produced
}

fn content_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(array) = content.as_array() {
        let joined: String = array
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect();
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    content
        .as_str()
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn location_path(update: &Value) -> Option<String> {
    update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|locations| locations.first())
        .and_then(|location| location.get("path"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn input_string(update: &Value, key: &str) -> Option<String> {
    update
        .get("rawInput")
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn map_tool_call(update: &Value) -> ToolCall {
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_owned();
    let kind = update
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("other");
    let path = location_path(update).or_else(|| input_string(update, "path"));
    match kind {
        "execute" => ToolCall::Exec {
            command: input_string(update, "command").unwrap_or_else(|| title.clone()),
        },
        "read" => ToolCall::ReadFile {
            path: path.unwrap_or_else(|| title.clone()),
        },
        "edit" => ToolCall::EditFile {
            path: path.unwrap_or_else(|| title.clone()),
            old_string: None,
            new_string: None,
        },
        "write" | "delete" | "move" => ToolCall::WriteFile {
            path: path.unwrap_or_else(|| title.clone()),
            content: None,
        },
        "search" => ToolCall::Search {
            pattern: title,
            path,
        },
        "fetch" => ToolCall::WebFetch {
            url: input_string(update, "url").unwrap_or(title),
            prompt: None,
        },
        _ => ToolCall::Unknown {
            name: title,
            input: update.get("rawInput").cloned(),
        },
    }
}

fn map_plan(update: &Value) -> Vec<TodoItem> {
    update
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let text = entry.get("content").and_then(Value::as_str)?;
                    let status = entry
                        .get("status")
                        .and_then(Value::as_str)
                        .map(TodoStatus::parse)
                        .unwrap_or_default();
                    Some(TodoItem::new(text, status))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn map_commands(update: &Value) -> Vec<SlashCommand> {
    update
        .get("availableCommands")
        .and_then(Value::as_array)
        .map(|commands| {
            commands
                .iter()
                .filter_map(|command| {
                    let name = command.get("name").and_then(Value::as_str)?;
                    Some(SlashCommand {
                        name: name.to_owned(),
                        description: command
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        input_hint: command
                            .get("input")
                            .and_then(|input| input.get("hint"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        is_skill: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn find_program(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let file_names = program_file_names(name);
    for dir in dirs {
        for file in &file_names {
            let candidate = dir.join(file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        // `pi-acp/node_modules/.bin/pi-acp` style installs.
        let nested = dir.join(name).join("bin").join(name);
        if nested.is_file() {
            return Some(nested);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for file in &file_names {
                let candidate = dir.join(file);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn program_file_names(name: &str) -> Vec<String> {
    let mut names = vec![name.to_owned()];
    #[cfg(windows)]
    {
        names.push(format!("{name}.exe"));
        names.push(format!("{name}.cmd"));
        names.push(format!("{name}.bat"));
    }
    if name == "dsh-acp" {
        let arch = std::env::consts::ARCH;
        if cfg!(target_os = "macos") {
            names.push(format!("dsh-acp-darwin-{arch}"));
        } else if cfg!(target_os = "linux") {
            names.push(format!("dsh-acp-linux-{arch}"));
        } else if cfg!(all(windows, target_arch = "aarch64")) {
            names.insert(0, "dsh-acp-windows-aarch64.exe".to_owned());
        }
    }
    names
}

/// Every place a bundled agent runtime can live, in priority order.
///
/// `project_roots` are the folders the current session works in. They come
/// after the release locations, so a bundle shipped next to the executable
/// always wins, but before nothing: an executable copied out of its bundle has
/// no `agents/` beside it, and the project it was pointed at may be a checkout
/// that carries the runtime.
fn bundled_dirs(project_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("WU_AGENT_BIN_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    let mut anchors = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.join("agents"));
        dirs.push(parent.join("resources").join("agents"));
        if let Some(install) = parent.parent() {
            // Windows installers keep the executable in `bin\` next to `agents\`.
            dirs.push(install.join("agents"));
        }
        // macOS app bundle layout: Contents/MacOS/wu -> Contents/Resources/agents
        if let Some(contents) = parent.parent() {
            dirs.push(contents.join("Resources").join("agents"));
        }
        dirs.push(parent.to_path_buf());
        anchors.push(parent.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        anchors.push(cwd);
    }
    anchors.extend(project_roots.iter().cloned());
    // Appended after every release location, so a directory shipped with the
    // executable always wins.
    dirs.extend(checkout_agent_dirs(&anchors));
    dirs
}

/// The agent runtime of a source checkout, for `cargo build` binaries.
///
/// `script/bundle-*` copies `crates/wu/resources/agents` next to the executable
/// for a release, but `cargo build` leaves the executable in `target/` with no
/// `agents` directory beside it, so Pi looks uninstalled in a development build.
/// The checkout is found at runtime by walking up from the executable, the
/// working directory and the folders the session works in: embedding a
/// build-time path such as `CARGO_MANIFEST_DIR` would put an absolute path in
/// the binary, which breaks as soon as the checkout moves or the build happens
/// somewhere else. Walking up only matches a machine with a checkout, and it is
/// consulted after every path a release uses, so shipped builds are unaffected.
fn checkout_agent_dirs(anchors: &[PathBuf]) -> Vec<PathBuf> {
    const CHECKOUT_LAYOUTS: &[&str] = &["crates/wu/resources/agents", "agents"];
    let mut dirs: Vec<PathBuf> = Vec::new();
    for anchor in anchors {
        for ancestor in anchor.ancestors() {
            for layout in CHECKOUT_LAYOUTS {
                let candidate = ancestor.join(layout);
                if candidate.is_dir() && !dirs.contains(&candidate) {
                    dirs.push(candidate);
                }
            }
        }
    }
    dirs
}

/// What a failed lookup looked for and the folders it checked, for the error
/// message. Without it the user only learns that the agent is missing, not
/// where a copied-out executable expects the bundled `agents` folder to be.
fn searched(missing: &str, dirs: &[PathBuf]) -> String {
    const SHOWN: usize = 8;
    let mut description = missing.to_owned();
    for dir in dirs.iter().take(SHOWN) {
        description.push_str("\n  ");
        description.push_str(&dir.display().to_string());
    }
    if dirs.len() > SHOWN {
        description.push_str("\n  …");
    }
    description
}

/// A launch that already resolved in this process.
///
/// Resolution reads the executable's location and the process working
/// directory, both fixed for the life of the process but easy to get wrong (a
/// shortcut with a different "Start in", an executable started by a shell in
/// another folder). A runtime found once must stay found, so later turns never
/// depend on that ambient state matching the current session.
static REMEMBERED_LAUNCHES: Mutex<Vec<(HarnessId, Launch)>> = Mutex::new(Vec::new());

fn remembered_launch(id: HarnessId) -> Option<Launch> {
    REMEMBERED_LAUNCHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|(cached, _)| *cached == id)
        .map(|(_, launch)| launch.clone())
}

fn remember_launch(id: HarnessId, launch: &Launch) {
    let mut launches = REMEMBERED_LAUNCHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !launches.iter().any(|(cached, _)| *cached == id) {
        launches.push((id, launch.clone()));
    }
}

/// The file name a bundled runtime uses for `name`.
fn bundled_program_file(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}


#[cfg(test)]
#[path = "acp_tests.rs"]
mod tests;
