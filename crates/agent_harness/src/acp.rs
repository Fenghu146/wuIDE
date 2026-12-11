//! A generic [Agent Client Protocol](https://agentclientprotocol.com) harness.
//!
//! Wu ships no ACP support of its own, but a handful of agents already speak
//! ACP over newline-delimited JSON-RPC on stdio (`dsh-acp` for DeepSeek,
//! `pi-acp` for Pi). This module drives any such agent and translates its
//! `session/update` notifications into Wu's [`AgentEvent`] stream.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use i18n::t;
use serde_json::{json, Value};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use crate::jsonrpc::{Incoming, RpcClient};
use crate::process::{Child, Command, Stdio};
use crate::proto::*;
use crate::{Harness, HarnessError, RunRequest};

#[path = "acp_pi.rs"]
mod acp_pi;

use acp_pi::{git_identity_env, pi_error_message, prepare_pi_home, LOCAL_PROVIDER_ID};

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

#[derive(Clone)]
struct AcpPreset {
    id: HarnessId,
    display_name: &'static str,
    /// Executable searched in the bundled `agents` directories and on `PATH`.
    program: &'static str,
    /// Extra arguments that always precede the user's own (e.g. a JS entrypoint).
    args: &'static [&'static str],
    /// Optional JS entrypoint (relative to the agent directory) for agents that
    /// are launched through a bundled Node runtime instead of a native binary.
    js_entry: Option<&'static str>,
    /// Optional flag for an isolated per-agent data directory (plugins, config).
    data_dir_flag: Option<&'static str>,
    fallback_models: &'static [(&'static str, &'static str)],
}

pub struct AcpHarness {
    preset: Arc<AcpPreset>,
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
            preset: Arc::new(preset),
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
            args: &[],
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
            args: &[],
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
        args.extend(self.preset.args.iter().map(|a| (*a).to_owned()));
        self.push_data_dir(&mut args);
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
    fn push_data_dir(&self, args: &mut Vec<String>) {
        let Some(flag) = self.preset.data_dir_flag else {
            return;
        };
        let slug = match self.preset.id {
            HarnessId::Dsh => "deepseek",
            HarnessId::Pi => "pi",
            _ => "agent",
        };
        let dir = paths::agents_data_dir().join(slug);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            log::warn!("failed to create ACP agent data dir {dir:?}: {error}");
        }
        args.push(flag.to_owned());
        args.push(dir.to_string_lossy().into_owned());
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
        let launch = self.resolve_launch(&session_roots(Path::new(&request.cwd)))?;
        let (event_tx, event_rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(256);
        let harness_id = self.preset.id;
        let deepseek_api_key = request.deepseek_api_key.clone();
        let interrupt_grace = self.interrupt_grace;
        let kill_grace = self.kill_grace;
        tokio::spawn(async move {
            drive(
                launch,
                request,
                controls,
                event_tx,
                harness_id,
                deepseek_api_key,
                interrupt_grace,
                kill_grace,
            )
            .await;
        });
        Ok(futures::stream::unfold(event_rx, |mut receiver| async move {
            receiver.recv().await.map(|event| (event, receiver))
        })
        .boxed())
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
        let ladder = PI_REASONING_LEVELS.to_vec();
        let mut models = Vec::new();
        let mut seen = HashSet::new();

        let json = read_json(&agent_dir.join("models.json"))?;
        let providers = provider_entries(&json)?;

        // The local provider leads so it becomes Wu's default; the rest keep the
        // order cc-switch wrote them in.
        let mut names: Vec<&String> = providers.keys().collect();
        names.sort_by_key(|name| u8::from(name.as_str() != LOCAL_PROVIDER_ID));
        for name in names {
            let entry = &providers[name];
            let has_key = entry
                .get("apiKey")
                .and_then(Value::as_str)
                .is_some_and(|key| !key.is_empty());
            if has_key {
                collect_models(&mut models, &mut seen, name, entry, &ladder);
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

/// Both `models.json` and `models-store.json` nest providers under `providers`;
/// tolerate a flat `{ provider: {...} }` layout too.
fn provider_entries(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    if let Some(map) = value.get("providers").and_then(Value::as_object) {
        return Some(map);
    }
    let map = value.as_object()?;
    if !map.is_empty() && map.values().all(Value::is_object) {
        Some(map)
    } else {
        None
    }
}

fn collect_models(
    out: &mut Vec<Model>,
    seen: &mut HashSet<String>,
    provider: &str,
    entry: &Value,
    ladder: &[ReasoningLevel],
) {
    let Some(list) = entry.get("models").and_then(Value::as_array) else {
        return;
    };
    for model in list {
        let Some(id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        let name = model.get("name").and_then(Value::as_str).unwrap_or(id);
        push_pi_model(
            out,
            seen,
            &format!("{provider}/{id}"),
            &format!("{provider}/{name}"),
            ladder,
        );
    }
}

fn push_pi_model(
    out: &mut Vec<Model>,
    seen: &mut HashSet<String>,
    id: &str,
    label: &str,
    ladder: &[ReasoningLevel],
) {
    if id.is_empty() || !seen.insert(id.to_owned()) {
        return;
    }
    out.push(Model {
        id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        reasoning_levels: ladder.to_vec(),
        options: Vec::new(),
    });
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

/// Push the chosen model and thinking effort to Pi before a prompt. Selecting a
/// missing model or an unsupported effort is not fatal — the run continues on
/// the agent's current settings — so failures are logged, not surfaced.
async fn apply_pi_selection(
    client: &RpcClient,
    session_id: &str,
    model: Option<&str>,
    reasoning: Option<ReasoningLevel>,
) {
    // Legacy fallback ids (`pi`, `deepseek-flash`) are not real Pi models; leave
    // them to the agent's own default instead of sending an unknown id.
    if let Some(model) = model.filter(|model| model.contains('/')) {
        if let Err(error) = client
            .request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": PI_MODEL_CONFIG_ID, "value": model}),
            )
            .await
        {
            log::warn!("failed to select Pi model {model}: {error}");
        }
    }
    if let Some(level) = reasoning {
        let value = pi_thinking_value(level);
        if let Err(error) = client
            .request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": PI_THINKING_CONFIG_ID, "value": value}),
            )
            .await
        {
            log::warn!("failed to set Pi thinking level {value}: {error}");
        }
    }
}

type EventSender = mpsc::Sender<Result<AgentEvent, HarnessError>>;

async fn send(events: &EventSender, event: AgentEvent) -> bool {
    events.send(Ok(event)).await.is_ok()
}

async fn drive(
    launch: Launch,
    request: RunRequest,
    controls: crate::RunControls,
    events: EventSender,
    harness_id: HarnessId,
    deepseek_api_key: Option<String>,
    interrupt_grace: Duration,
    kill_grace: Duration,
) {
    if let Err(error) = drive_inner(
        launch,
        request,
        controls,
        &events,
        harness_id,
        deepseek_api_key,
        interrupt_grace,
        kill_grace,
    )
    .await
    {
        let message = error.to_string();
        send(&events, AgentEvent::Error { message: message.clone() }).await;
        send(
            &events,
            AgentEvent::Done {
                status: DoneStatus::Errored,
                result: None,
                error: Some(message),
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
    deepseek_api_key: Option<String>,
    interrupt_grace: Duration,
    kill_grace: Duration,
) -> Result<(), HarnessError> {
    let cwd = resolve_cwd(&request.cwd)?;

    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // Keep the child out of our console window.
        command.creation_flags(0x0800_0000);
    }
    if !launch.path_prepend.is_empty() {
        let mut paths = launch.path_prepend.clone();
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        command.env("PATH", std::env::join_paths(paths).unwrap_or_default());
    }
    // The in-app setting outranks an inherited DEEPSEEK_API_KEY. When it is empty the
    // child keeps the environment it inherited, so scripted runs still work and
    // dsh-acp's own --api-key flag stays available.
    if harness_id == HarnessId::Dsh
        && let Some(api_key) = deepseek_api_key.filter(|key| !key.trim().is_empty())
    {
        command.env("DEEPSEEK_API_KEY", api_key);
    }
    // pi-acp resolves the `pi` executable itself; give it an absolute path so it
    // works when `pi` lives in our bundled node_modules instead of the machine.
    if harness_id == HarnessId::Pi
        && let Some(parent) = launch.program.parent()
    {
        let bin = parent.join("node_modules").join(".bin");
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
        prepare_pi_home(&launch.program, &launch.agent_dir)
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

    let (client, mut incoming) = RpcClient::new(stdin, stdout);

    let init = client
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

    let session = match request.resume.as_deref() {
        Some(previous) => match client
            .request(
                "session/load",
                json!({
                    "sessionId": previous,
                    "cwd": cwd.to_string_lossy(),
                    "mcpServers": &request.mcp_servers
                }),
            )
            .await
        {
            Ok(loaded) => loaded,
            Err(error) => {
                log::debug!(
                    target: "agent_harness::acp",
                    "session/load failed, starting a new session: {error}"
                );
                client
                    .request(
                        "session/new",
                        json!({ "cwd": cwd.to_string_lossy(), "mcpServers": &request.mcp_servers }),
                    )
                    .await?
            }
        },
        None => {
            client
                .request(
                    "session/new",
                    json!({ "cwd": cwd.to_string_lossy(), "mcpServers": &request.mcp_servers }),
                )
                .await?
        }
    };
    let session_id = session
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| request.resume.clone())
        .ok_or_else(|| HarnessError::Protocol("agent did not return a sessionId".into()))?;

    // ACP `session/load` replays the stored conversation as `session/update`
    // notifications so a fresh client can rebuild its view. Wu keeps its own
    // transcript and renders it separately, so anything queued before we send
    // the prompt is history replay, not this turn's output. Drop it, otherwise
    // every resumed turn shows the previous answer again. Answer any request the
    // agent made while replaying so it is not left waiting.
    while let Ok(message) = incoming.try_recv() {
        if let Incoming::Request {
            id,
            method,
            params,
        } = message
        {
            handle_request(&client, &id, &method, &params, &controls.permission);
        }
    }

    if harness_id == HarnessId::Pi {
        apply_pi_selection(&client, &session_id, request.model.as_deref(), request.reasoning)
            .await;
    }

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

    let prompt = prompt_blocks(&request);
    let prompt_future = client.request_now(
        "session/prompt",
        json!({ "sessionId": session_id, "prompt": prompt }),
    );
    let (done_tx, mut done_rx) = mpsc::channel::<Result<Value, HarnessError>>(1);
    tokio::spawn(async move {
        let result = prompt_future.await;
        let _ = done_tx.send(result).await;
    });

    let _steering = controls.steering;
    let interrupt = controls.interrupt;
    let permission = controls.permission;

    let mut final_status = DoneStatus::Completed;
    let mut final_error: Option<String> = None;
    let mut saw_output = false;

    loop {
        tokio::select! {
            _ = interrupt.cancelled() => {
                client.notify("session/cancel", Some(json!({ "sessionId": session_id })));
                final_status = DoneStatus::Interrupted;
                break;
            }
            result = done_rx.recv() => {
                match result {
                    Some(Ok(value)) => {
                        let stop = value.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                        match stop {
                            "cancelled" => final_status = DoneStatus::Interrupted,
                            "refusal" => {
                                final_status = DoneStatus::Errored;
                                final_error = Some(t!("The agent refused the request.").to_string());
                            }
                            _ => final_status = DoneStatus::Completed,
                        }
                    }
                    Some(Err(error)) => {
                        final_status = DoneStatus::Errored;
                        final_error = Some(error.to_string());
                    }
                    None => break,
                }
                break;
            }
            message = incoming.recv() => {
                match message {
                    Some(Incoming::Notification { method, params }) => {
                        if method == "session/update" && handle_update(&params, events).await {
                            saw_output = true;
                        }
                    }
                    Some(Incoming::Request { id, method, params }) => {
                        handle_request(&client, &id, &method, &params, &permission);
                    }
                    Some(Incoming::Eof) | None => {
                        final_status = DoneStatus::Errored;
                        final_error = Some(t!("The agent exited before finishing.").to_string());
                        break;
                    }
                }
            }
        }
    }

    // Give the child a moment, then stop it.
    let _ = tokio::time::timeout(interrupt_grace, child.wait()).await;
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(kill_grace, child.wait()).await;
    }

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

fn resolve_cwd(cwd: &str) -> Result<PathBuf, HarnessError> {
    if cwd.is_empty() {
        return std::env::current_dir().map_err(HarnessError::Io);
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

fn prompt_blocks(request: &RunRequest) -> Vec<Value> {
    vec![json!({ "type": "text", "text": request.prompt })]
}

fn handle_request(
    client: &RpcClient,
    id: &Value,
    method: &str,
    params: &Value,
    permission: &tokio::sync::watch::Receiver<PermissionMode>,
) {
    match method {
        "session/request_permission" => {
            let mode = *permission.borrow();
            let response = permission_response(mode, params);
            client.respond(id, response);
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

fn permission_response(permission: PermissionMode, params: &Value) -> Value {
    let auto_allow = matches!(
        permission,
        PermissionMode::FullAccess
            | PermissionMode::Auto
            | PermissionMode::AcceptEdits
            | PermissionMode::DontAsk
            | PermissionMode::ApproveForMe
    );
    let options = params.get("options").and_then(Value::as_array);

    let option_id = |prefixes: &[&str]| -> Option<String> {
        options.and_then(|opts| {
            opts.iter().find_map(|option| {
                let kind = option.get("kind").and_then(Value::as_str).unwrap_or("");
                if prefixes.iter().any(|prefix| kind.starts_with(prefix)) {
                    option
                        .get("optionId")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                } else {
                    None
                }
            })
        })
    };

    let chosen = if auto_allow {
        option_id(&["allow"]).or_else(|| {
            options.and_then(|opts| opts.first()).and_then(|option| {
                option
                    .get("optionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        })
    } else {
        option_id(&["reject"])
    };

    match chosen {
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
            let commands = map_commands(update);
            if !commands.is_empty() {
                send(events, AgentEvent::AvailableCommands { commands }).await;
            }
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
            .collect::<Vec<_>>()
            .join("");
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
    let kind = update.get("kind").and_then(Value::as_str).unwrap_or("other");
    let path = location_path(update);
    match kind {
        "execute" => ToolCall::Exec {
            command: input_string(update, "command").unwrap_or_else(|| title.clone()),
        },
        "read" => ToolCall::ReadFile {
            path: path.unwrap_or_default(),
        },
        "edit" => ToolCall::EditFile {
            path: path.unwrap_or_default(),
            old_string: None,
            new_string: None,
        },
        "write" | "delete" | "move" => ToolCall::WriteFile {
            path: path.unwrap_or_default(),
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
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut names = vec![name.to_owned()];
    #[cfg(windows)]
    {
        names.push(format!("{name}.exe"));
        names.push(format!("{name}.cmd"));
        names.push(format!("{name}.bat"));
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
