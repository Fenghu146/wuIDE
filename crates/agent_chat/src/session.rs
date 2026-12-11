use agent_harness::{
    AcpHarness, AgentEvent, CancellationToken, ClaudeHarness, CodexHarness, DoneStatus,
    ExternalSession, Harness, HarnessId, McpEnvVariable, McpServerStdio, Model, OpencodeHarness,
    PermissionMode, ReasoningLevel, RunControls, RunRequest, SkillRef, SlashCommand, SteerMessage,
    ToolCall, UserInputAnswer, UserInputQuestion, usage::PlanUsage,
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use futures::{FutureExt as _, StreamExt as _, future::Shared};
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};
use i18n::{n, t};
use language::LanguageRegistry;
use markdown::Markdown;
use serde::{Deserialize, Serialize};
use settings::{AutoCompactMode, Settings as _};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use util::ResultExt as _;

use crate::{AgentChatSettings, AgentKind, commit_message};

const FIRST_MESSAGE_TITLE_CHARS: usize = 20;
const AGENT_TITLE_CHARS: usize = 60;
/// The words of a first message that a title keeps.
const TITLE_LABEL_CHARS: usize = 24;
/// The file hint a title puts before the words, such as `src/order.rs`.
const TITLE_FILE_CHARS: usize = 18;
/// A title never grows past this, file hint and words together.
const TITLE_CHARS: usize = 36;
const SMART_TITLE_TIMEOUT: Duration = Duration::from_secs(20);
const SMART_TITLE_CONTEXT_CHARS: usize = 1_200;
/// Below this many visible chats, archiving would hide more than it tidies.
const AUTO_ARCHIVE_MIN_TOTAL: usize = 30;
const AUTO_ARCHIVE_MAX_BATCH: usize = 50;
const AUTO_ARCHIVE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const TOOL_OUTPUT_MAX_CHARS: usize = 200_000;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const USAGE_FORCED_MIN_INTERVAL: Duration = Duration::from_secs(30);
const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
/// How often a catalogue backed by a user-editable config file is re-read. Kept
/// short so editing the config in cc-switch shows up without restarting Wu.
const CONFIG_CATALOG_REFRESH: Duration = Duration::from_secs(3);
const NEW_CHAT_TITLE: &str = n!("New chat");
const FORKED_NOTICE: &str = n!("Forked from \"{title}\"");
const SIDE_CHAT_NOTICE: &str = n!("Side chat of \"{title}\"");
const CONTINUED_NOTICE: &str = n!("Continued from a saved {source} chat");
const KEEPS_LIMITS_NOTICE: &str =
    n!("{agent} keeps its current limits until this turn ends, then uses the new permission mode.");

pub(crate) fn display_title(title: &str) -> SharedString {
    if title.is_empty() {
        i18n::translate(NEW_CHAT_TITLE)
    } else if title == agent_harness::opencode::UNTITLED_CHAT {
        i18n::translate(agent_harness::opencode::UNTITLED_CHAT)
    } else {
        SharedString::from(title.to_owned())
    }
}

pub(crate) fn translated_notice(text: &SharedString) -> SharedString {
    if let Some(translation) = i18n::lookup(text) {
        return translation;
    }
    for template in [FORKED_NOTICE, SIDE_CHAT_NOTICE] {
        for default_title in [NEW_CHAT_TITLE, agent_harness::opencode::UNTITLED_CHAT] {
            let filled = i18n::format(
                SharedString::new_static(template),
                &[("title", &default_title)],
            );
            if filled == *text {
                return i18n::format(
                    i18n::translate(template),
                    &[("title", &i18n::translate(default_title))],
                );
            }
        }
    }
    i18n::translate_filled(
        text,
        &[
            FORKED_NOTICE,
            SIDE_CHAT_NOTICE,
            CONTINUED_NOTICE,
            KEEPS_LIMITS_NOTICE,
        ],
    )
    .unwrap_or_else(|| text.clone())
}

fn metadata_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.meta.json"))
}

fn entries_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.entries.json"))
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    let _guard = FILE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = path
        .parent()
        .context("session file has no parent directory")?;
    std::fs::create_dir_all(directory)?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

pub(crate) fn diff_for_call(call: &ToolCall) -> Option<agent_harness::ToolDiff> {
    match call {
        ToolCall::EditFile {
            path,
            old_string,
            new_string: Some(new_string),
        } => Some(agent_harness::ToolDiff {
            path: path.clone(),
            old_text: Some(old_string.clone().unwrap_or_default()),
            new_text: new_string.clone(),
        }),
        ToolCall::WriteFile {
            path,
            content: Some(content),
        } => Some(agent_harness::ToolDiff {
            path: path.clone(),
            old_text: None,
            new_text: content.clone(),
        }),
        _ => None,
    }
}

fn attachment_paths(attachments: &[PathBuf]) -> Vec<String> {
    attachments
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn title_from(text: &str) -> String {
    shortened_title(text, FIRST_MESSAGE_TITLE_CHARS)
}

fn agent_title(text: &str) -> String {
    shortened_title(text, AGENT_TITLE_CHARS)
}

/// Where a chat's title came from. A title keeps its source so that a name the
/// user typed is never replaced, and so that an upgrade can tell the titles it
/// made itself from the ones it inherits from saved chats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    /// Shortened from the first message; free to replace.
    Auto,
    /// Written by the agent or by a model the user asked for.
    Agent,
    /// Typed by the user; never replaced.
    User,
}

/// A chat's first title: the files it points at, then the words the user typed.
///
/// The words come from the composer before its chips expand, so a chat that
/// starts with the project digest or a code selection is named after what the
/// user asked, not after the context that went with it.
fn title_for_prompt(prompt: &Prompt) -> String {
    let source = prompt.title_hint.as_deref().unwrap_or(prompt.text.as_str());
    let (words, mut files) = split_references(source);
    if files.is_empty() {
        files.extend(prompt.attachments.iter().filter_map(|path| file_hint(path)));
    }
    let label = shortened_title(&words, TITLE_LABEL_CHARS);
    let file = files.first().cloned().unwrap_or_default();
    let title = match (file.is_empty(), label.is_empty()) {
        (true, true) => String::new(),
        (true, false) => label,
        (false, true) => file,
        (false, false) => format!("{file} · {label}"),
    };
    shortened_title(&title, TITLE_CHARS)
}

/// Splits a composer message into the words worth naming a chat after and the
/// files it points at. Chips in a composer message are `@` tokens, such as
/// `@crates/store/src/order.rs L1-L20`, `@diag path:12:4 -`, `@digest 20` or
/// `@diagnostics 3 #7`; everything else is the user's own text.
fn split_references(text: &str) -> (String, Vec<String>) {
    let mut words = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut parts = text.split_whitespace().peekable();
    while let Some(part) = parts.next() {
        let Some(token) = part.strip_prefix('@') else {
            words.push(part);
            continue;
        };
        let file = match token {
            "digest" | "diagnostics" => {
                parts.next();
                None
            }
            "diag" => {
                let path = parts.next().unwrap_or_default();
                let path = path.split(':').next().unwrap_or(path);
                parts.next();
                path_hint(path)
            }
            _ if token.contains('.') || token.contains('/') || token.contains('\\') => {
                // A selection chip carries its line range as the next word.
                if parts.peek().is_some_and(|next| is_line_range(next)) {
                    parts.next();
                }
                path_hint(token)
            }
            _ => {
                words.push(part);
                continue;
            }
        };
        if let Some(file) = file
            && !files.contains(&file)
        {
            files.push(file);
        }
    }
    (words.join(" "), files)
}

fn is_line_range(word: &str) -> bool {
    let Some((start, end)) = word.strip_prefix('L').and_then(|rest| rest.split_once("-L"))
    else {
        return false;
    };
    start.parse::<u32>().is_ok_and(|start| start > 0) && end.parse::<u32>().is_ok_and(|end| end > 0)
}

/// The last two segments of a path, such as `src/order.rs`, which is long enough
/// to mean something and short enough to lead a title.
fn file_hint(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .map(|parent| parent.to_string_lossy());
    let hint = match parent {
        Some(parent) if name.chars().count() < TITLE_FILE_CHARS => {
            format!("{parent}/{name}")
        }
        _ => name.into_owned(),
    };
    let hint = shortened_title(&hint, TITLE_FILE_CHARS);
    (!hint.is_empty()).then_some(hint)
}

fn path_hint(path: &str) -> Option<String> {
    file_hint(Path::new(path))
}

/// The request a smart title sends: the first question, the first reply and the
/// files the chat already names, each clipped so the call stays small.
fn smart_title_prompt(question: &str, reply: &str) -> String {
    let question = clip_chars(&agent_harness::view::single_line(question), SMART_TITLE_CONTEXT_CHARS);
    let reply = clip_chars(&agent_harness::view::single_line(reply), SMART_TITLE_CONTEXT_CHARS);
    format!(
        "Name this chat. Reply with the title only: one line, at most 24 characters, \
         no quotes and no closing period. Name what the user is trying to do, not the files.\n\n\
         User: {question}\n\nAssistant: {reply}"
    )
}

/// The first non-empty line of a model's reply, without the quoting models like
/// to wrap a title in.
fn clean_title(reply: &str) -> String {
    let line = reply
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line = line
        .strip_prefix("Title:")
        .or_else(|| line.strip_prefix("标题："))
        .unwrap_or(line);
    line.trim_matches(|character: char| {
        matches!(
            character,
            '#' | '*' | '"' | '\'' | '`' | '「' | '」' | '。' | ':' | '：'
        )
    })
    .trim()
    .to_string()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

fn shortened_title(text: &str, max_chars: usize) -> String {
    let line = agent_harness::view::single_line(text);
    if line.chars().count() <= max_chars {
        return line;
    }
    let mut title: String = line.chars().take(max_chars - 1).collect();
    title.push('…');
    title
}

fn truncate_output(text: String) -> String {
    if text.chars().count() <= TOOL_OUTPUT_MAX_CHARS {
        return text;
    }
    let mut truncated: String = text.chars().take(TOOL_OUTPUT_MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

impl AgentKind {
    pub(crate) fn harness_id(self) -> HarnessId {
        match self {
            AgentKind::Claude => HarnessId::ClaudeCode,
            AgentKind::Codex => HarnessId::Codex,
            AgentKind::Opencode => HarnessId::Opencode,
            AgentKind::DeepSeek => HarnessId::Dsh,
            AgentKind::Pi => HarnessId::Pi,
        }
    }

    fn new_harness(self) -> Arc<dyn Harness> {
        match self {
            AgentKind::Claude => Arc::new(ClaudeHarness::new()),
            AgentKind::Codex => Arc::new(CodexHarness::new()),
            AgentKind::Opencode => Arc::new(OpencodeHarness::new()),
            AgentKind::DeepSeek => Arc::new(AcpHarness::deepseek()),
            AgentKind::Pi => Arc::new(AcpHarness::pi()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunSettings {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningLevel>,
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub permission: PermissionMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactMode {
    Off,
    Conservative,
    #[default]
    Balanced,
    Aggressive,
    Custom,
}

/// Declaration order is the retention priority: earlier kinds survive
/// truncation first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RetainedKind {
    Task,
    CodeEdit,
    Diagnostic,
    RecentTurn,
    ToolOutput,
    RepoMapDigest,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedItem {
    pub kind: RetainedKind,
    pub summary: String,
}

/// Token usage measured for one user turn, shown beside that turn on the
/// session timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub turn: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

const MAX_RETAINED_ITEMS: usize = 12;
const MAX_SUMMARY_CHARS: usize = 120;
const MAX_ACTIVE_FILES: usize = 40;
const MAX_COMPACT_INSTRUCTIONS_CHARS: usize = 900;
const MAX_COMPACT_DIGEST_CHARS: usize = 400;
const MAX_COMPACT_TASK_CHARS: usize = 160;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub tokens: Option<u64>,
    pub window: Option<u64>,
    #[serde(default)]
    pub compact_mode: Option<CompactMode>,
    /// Fraction of the context window at which compaction was triggered.
    #[serde(default)]
    pub trigger_fraction: Option<f32>,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub before_tokens: Option<u64>,
    #[serde(default)]
    pub retained: Vec<RetainedItem>,
    /// Files open or edited when the snapshot was taken.
    #[serde(default)]
    pub active_files: Vec<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub captured_at: i64,
}

impl ContextSnapshot {
    pub fn fraction(&self) -> Option<f64> {
        Some(self.tokens? as f64 / self.window.filter(|window| *window > 0)? as f64)
    }

    /// The recorded threshold, validated so it can drive a progress marker.
    pub fn trigger_fraction(&self) -> Option<f32> {
        let fraction = self.trigger_fraction?;
        (fraction.is_finite() && fraction > 0.0 && fraction <= 1.0).then_some(fraction)
    }

    /// A snapshot without detail fields, kept so a timeline still shows that a
    /// compaction happened without growing metadata without bound.
    pub fn to_tombstone(self) -> Self {
        Self {
            tokens: self.tokens,
            window: self.window,
            before_tokens: self.before_tokens,
            manual: self.manual,
            captured_at: self.captured_at,
            ..Default::default()
        }
    }
}

/// Truncate a snapshot to its bounded form before it reaches disk. Keeps the
/// highest-value retained items first, newest within a kind.
pub fn bounded_snapshot(mut snapshot: ContextSnapshot) -> ContextSnapshot {
    snapshot.retained.sort_by_key(|item| item.kind);
    snapshot.retained.truncate(MAX_RETAINED_ITEMS);
    for item in &mut snapshot.retained {
        item.summary.truncate(MAX_SUMMARY_CHARS);
    }
    snapshot.active_files.truncate(MAX_ACTIVE_FILES);
    snapshot
}

pub fn compact_mode_for(mode: AutoCompactMode) -> CompactMode {
    match mode {
        AutoCompactMode::Conservative => CompactMode::Conservative,
        AutoCompactMode::Balanced => CompactMode::Balanced,
        AutoCompactMode::Aggressive => CompactMode::Aggressive,
        AutoCompactMode::Custom => CompactMode::Custom,
    }
}

pub fn compact_mode_trigger_fraction(mode: AutoCompactMode) -> Option<f32> {
    match mode {
        AutoCompactMode::Conservative => Some(0.85),
        AutoCompactMode::Balanced => Some(0.75),
        AutoCompactMode::Aggressive => Some(0.5),
        AutoCompactMode::Custom => None,
    }
}

/// IDE state the agent cannot reconstruct from its own transcript. It is turned
/// into `/compact` instructions and into retained items for the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionContext {
    pub active_files: Vec<String>,
    pub task: Option<String>,
    pub diagnostics: Option<usize>,
    pub repo_digest: Option<String>,
    pub branch: Option<String>,
}

impl CompactionContext {
    pub fn with_digest(mut self, digest: String) -> Self {
        self.repo_digest = Some(digest);
        self
    }

    pub fn instructions(&self) -> String {
        let mut lines =
            vec![t!("Keep this summary focused on the work still in progress.").to_string()];
        if !self.active_files.is_empty() {
            let files: Vec<String> = self
                .active_files
                .iter()
                .take(12)
                .map(|file| clip_chars(file, 80))
                .collect();
            lines.push(t!("Open files: {files}", files = files.join(", ")).to_string());
        }
        if let Some(task) = self
            .task
            .as_ref()
            .map(|task| clip_chars(&agent_harness::view::single_line(task), MAX_COMPACT_TASK_CHARS))
            .filter(|task| !task.is_empty())
        {
            lines.push(t!("Current task: {task}", task = task).to_string());
        }
        if let Some(count) = self.diagnostics.filter(|count| *count > 0) {
            lines.push(t!("Open diagnostics: {count}", count = count).to_string());
        }
        if let Some(digest) = self
            .repo_digest
            .as_ref()
            .map(|digest| clip_chars(digest, MAX_COMPACT_DIGEST_CHARS))
            .filter(|digest| !digest.is_empty())
        {
            lines.push(t!("Repository map digest: {digest}", digest = digest).to_string());
        }
        lines.push(t!("Summarize decisions and code state; do not answer the task.").to_string());
        clip_chars(&lines.join("\n"), MAX_COMPACT_INSTRUCTIONS_CHARS)
    }

    pub fn retained_items(&self) -> Vec<RetainedItem> {
        let mut items = Vec::new();
        if let Some(task) = self
            .task
            .as_ref()
            .map(|task| clip_chars(&agent_harness::view::single_line(task), MAX_SUMMARY_CHARS))
            .filter(|task| !task.is_empty())
        {
            items.push(RetainedItem {
                kind: RetainedKind::Task,
                summary: task,
            });
        }
        if let Some(count) = self.diagnostics.filter(|count| *count > 0) {
            items.push(RetainedItem {
                kind: RetainedKind::Diagnostic,
                summary: t!("{count} diagnostics", count = count).to_string(),
            });
        }
        if let Some(digest) = self
            .repo_digest
            .as_ref()
            .map(|digest| clip_chars(&agent_harness::view::single_line(digest), MAX_SUMMARY_CHARS))
            .filter(|digest| !digest.is_empty())
        {
            items.push(RetainedItem {
                kind: RetainedKind::RepoMapDigest,
                summary: digest,
            });
        }
        for file in self.active_files.iter().take(8) {
            items.push(RetainedItem {
                kind: RetainedKind::Other,
                summary: clip_chars(file, MAX_SUMMARY_CHARS),
            });
        }
        items.truncate(MAX_RETAINED_ITEMS);
        items
    }
}

const MAX_SNAPSHOTS_PER_SESSION: usize = 8;
const MAX_SESSION_SNAPSHOT_BYTES: usize = 256 * 1024;

impl ContextSnapshot {
    fn estimated_bytes(&self) -> usize {
        serde_json::to_vec(self).map(|json| json.len()).unwrap_or(0)
    }

    /// A tombstone keeps the fact that something happened, but none of the
    /// detail that is expensive to keep on disk.
    pub(crate) fn is_tombstone(&self) -> bool {
        self.retained.is_empty()
            && self.active_files.is_empty()
            && self.compact_mode.is_none()
            && self.branch.is_none()
    }
}

/// Keep the per-session history bounded. The oldest snapshots lose their
/// detail first; only an over-budget list of tombstones drops a marker.
pub fn append_snapshot(snapshots: &mut Vec<ContextSnapshot>, snapshot: ContextSnapshot) {
    snapshots.push(bounded_snapshot(snapshot));
    while snapshots.len() > MAX_SNAPSHOTS_PER_SESSION {
        let oldest_tombstone = snapshots
            .iter()
            .position(ContextSnapshot::is_tombstone)
            .unwrap_or(0);
        snapshots.remove(oldest_tombstone);
    }
    while snapshots.len() > 1
        && snapshots
            .iter()
            .map(ContextSnapshot::estimated_bytes)
            .sum::<usize>()
            > MAX_SESSION_SNAPSHOT_BYTES
    {
        match snapshots.iter().position(|entry| !entry.is_tombstone()) {
            Some(index) => {
                let tombstone = snapshots[index].clone().to_tombstone();
                snapshots[index] = tombstone;
            }
            None => {
                snapshots.remove(0);
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: String,
    pub kind: AgentKind,
    pub title: String,
    /// Who wrote `title`. `None` marks a chat saved before titles had a source,
    /// which no automatic rule may rename.
    #[serde(default)]
    pub title_source: Option<TitleSource>,
    pub cwd: PathBuf,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub settings: RunSettings,
    #[serde(default)]
    pub context: Option<ContextSnapshot>,
    /// Bounded history of compactions and manual snapshots for the timeline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshots: Vec<ContextSnapshot>,
    /// Token usage measured for each user turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_usages: Vec<TurnUsage>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub side_chat: bool,
    #[serde(default)]
    pub fork_context: Option<String>,
    /// The parent's agent session, copied by the agent itself on the fork's first run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_source: Option<String>,
    #[serde(default)]
    pub outcome: Option<ChatOutcome>,
    #[serde(default)]
    pub unseen: bool,
    /// When the chat was archived; `None` while it shows in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
    /// Archived by the time rule rather than by hand, so it can be undone as a batch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_archived: bool,
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    #[serde(default)]
    pub branch: Option<String>,
    /// The agent's id for a message taken back to edit, forgotten by the agent on the next run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_prompt: Option<String>,
}

impl SessionMetadata {
    fn new(kind: AgentKind, cwd: PathBuf, settings: RunSettings) -> Self {
        let created_at = now();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title: String::new(),
            title_source: Some(TitleSource::Auto),
            cwd,
            created_at,
            updated_at: created_at,
            native_session_id: None,
            settings,
            context: None,
            snapshots: Vec::new(),
            turn_usages: Vec::new(),
            pinned: false,
            parent_id: None,
            side_chat: false,
            fork_context: None,
            fork_source: None,
            outcome: None,
            unseen: false,
            archived_at: None,
            auto_archived: false,
            project_root: None,
            branch: None,
            dropped_prompt: None,
        }
    }

    pub fn project_root(&self) -> &Path {
        self.project_root.as_deref().unwrap_or(&self.cwd)
    }

    fn is_in(&self, roots: &[PathBuf]) -> bool {
        roots.iter().any(|root| root == self.project_root())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatOutcome {
    Completed,
    Errored,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prompt {
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub skills: Vec<SkillRef>,
    /// What the user typed before the composer's chips expanded into `text`, so
    /// a chat can be named after the question instead of its context.
    pub title_hint: Option<String>,
}

impl Prompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }

    pub fn merge(&mut self, other: Prompt) {
        if !other.text.trim().is_empty() {
            if !self.text.trim().is_empty() {
                self.text.push_str("\n\n");
            }
            self.text.push_str(&other.text);
        }
        if self.title_hint.is_none() {
            self.title_hint = other.title_hint;
        }
        self.attachments.extend(other.attachments);
        self.skills.extend(other.skills);
    }
}

impl From<String> for Prompt {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

pub struct QueuedMessage {
    pub id: u64,
    pub prompt: Prompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Completed,
    Failed,
    Canceled,
}

pub struct ToolEntry {
    pub id: String,
    pub call: ToolCall,
    pub status: ToolStatus,
    pub output: Option<SharedString>,
    pub diff: Option<agent_harness::ToolDiff>,
}

pub enum Entry {
    User {
        text: SharedString,
        at: i64,
        attachments: Vec<PathBuf>,
        skills: Vec<SkillRef>,
        undelivered: bool,
    },
    Assistant { markdown: Entity<Markdown>, at: i64 },
    Thinking(Entity<Markdown>),
    Tool(ToolEntry),
    Notice { text: SharedString, is_error: bool },
    Image { path: PathBuf },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SerializedEntry {
    User {
        text: String,
        #[serde(default)]
        at: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<SkillRef>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        undelivered: bool,
    },
    Assistant {
        text: String,
        #[serde(default)]
        at: i64,
    },
    Thinking {
        text: String,
    },
    Tool {
        id: String,
        call: ToolCall,
        status: ToolStatus,
        #[serde(default)]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<agent_harness::ToolDiff>,
    },
    Notice {
        text: String,
        is_error: bool,
    },
    Image {
        path: PathBuf,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedTranscript {
    EntriesOnly(Vec<SerializedEntry>),
    Current {
        entries: Vec<SerializedEntry>,
        #[serde(default)]
        subagents: Vec<SavedSubagent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queue: Vec<SavedPrompt>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        columns: Vec<SavedCompareColumn>,
    },
}

#[derive(Serialize, Deserialize)]
struct SavedPrompt {
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<SkillRef>,
}

impl From<SavedPrompt> for Prompt {
    fn from(saved: SavedPrompt) -> Self {
        Self {
            text: saved.text,
            attachments: saved.attachments,
            skills: saved.skills,
            title_hint: None,
        }
    }
}

impl From<&Prompt> for SavedPrompt {
    fn from(prompt: &Prompt) -> Self {
        Self {
            text: prompt.text.clone(),
            attachments: prompt.attachments.clone(),
            skills: prompt.skills.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedSubagent {
    id: String,
    entries: Vec<SerializedEntry>,
    #[serde(default)]
    status: Option<DoneStatus>,
}

#[derive(Serialize, Deserialize)]
struct SavedCompareColumn {
    id: String,
    kind: AgentKind,
    #[serde(default)]
    entries: Vec<SerializedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    turn_usages: Vec<TurnUsage>,
    #[serde(default)]
    status: Option<DoneStatus>,
}

#[derive(Default)]
struct Transcript {
    entries: Vec<Entry>,
    text_block_open: bool,
}

impl Transcript {
    fn load(entries: Vec<SerializedEntry>, languages: &Arc<LanguageRegistry>, cx: &mut App) -> Self {
        Self {
            entries: entries
                .into_iter()
                .filter(|entry| {
                    !matches!(entry, SerializedEntry::Thinking { text } if text.trim().is_empty())
                })
                .map(|entry| deserialize_entry(entry, languages, cx))
                .collect(),
            text_block_open: false,
        }
    }

    fn append_text(
        &mut self,
        text: &str,
        thinking: bool,
        languages: &Arc<LanguageRegistry>,
        cx: &mut App,
    ) {
        if text.is_empty() {
            return;
        }
        let extends_last = self.text_block_open
            && matches!(
                (self.entries.last(), thinking),
                (Some(Entry::Assistant { .. }), false) | (Some(Entry::Thinking(_)), true)
            );
        if extends_last {
            match self.entries.last_mut() {
                Some(Entry::Assistant { markdown, at }) => {
                    *at = now();
                    markdown.update(cx, |markdown, cx| markdown.append(text, cx));
                }
                Some(Entry::Thinking(markdown)) => {
                    markdown.update(cx, |markdown, cx| markdown.append(text, cx));
                }
                _ => {}
            }
        } else {
            let markdown = new_markdown(text.to_string(), languages, cx);
            self.entries.push(if thinking {
                Entry::Thinking(markdown)
            } else {
                Entry::Assistant {
                    markdown,
                    at: now(),
                }
            });
            self.text_block_open = true;
        }
    }

    fn push_user(&mut self, text: String, attachments: Vec<PathBuf>, skills: Vec<SkillRef>) {
        self.text_block_open = false;
        self.entries.push(Entry::User {
            text: text.into(),
            at: now(),
            attachments,
            skills,
            undelivered: false,
        });
    }

    fn push_notice(&mut self, text: String, is_error: bool) {
        self.text_block_open = false;
        self.entries.push(Entry::Notice {
            text: text.into(),
            is_error,
        });
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut ToolEntry> {
        self.entries.iter_mut().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    fn tool(&self, id: &str) -> Option<&ToolEntry> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    fn start_tool(&mut self, id: String, call: ToolCall) {
        self.text_block_open = false;
        let diff = diff_for_call(&call);
        if let Some(tool) = self.tool_mut(&id) {
            tool.call = call;
            if diff.is_some() {
                tool.diff = diff;
            }
        } else {
            self.entries.push(Entry::Tool(ToolEntry {
                id,
                call,
                status: ToolStatus::Running,
                output: None,
                diff,
            }));
        }
    }

    fn finish_tool(
        &mut self,
        id: &str,
        is_error: bool,
        output: Option<String>,
        diff: Option<agent_harness::ToolDiff>,
    ) {
        if let Some(tool) = self.tool_mut(id) {
            tool.status = if is_error {
                ToolStatus::Failed
            } else {
                ToolStatus::Completed
            };
            tool.output = output.map(|output| truncate_output(output).into());
            if diff.is_some() {
                tool.diff = diff;
            }
        }
    }

    fn cancel_running_tools(&mut self) {
        for entry in &mut self.entries {
            if let Entry::Tool(tool) = entry
                && tool.status == ToolStatus::Running
            {
                tool.status = ToolStatus::Canceled;
            }
        }
    }

    fn serialize(&self, cx: &App) -> Vec<SerializedEntry> {
        self.entries
            .iter()
            .map(|entry| match entry {
                Entry::User {
                    text,
                    at,
                    attachments,
                    skills,
                    undelivered,
                } => SerializedEntry::User {
                    text: text.to_string(),
                    at: *at,
                    attachments: attachments.clone(),
                    skills: skills.clone(),
                    undelivered: *undelivered,
                },
                Entry::Assistant { markdown, at } => SerializedEntry::Assistant {
                    text: markdown.read(cx).source().to_string(),
                    at: *at,
                },
                Entry::Thinking(markdown) => SerializedEntry::Thinking {
                    text: markdown.read(cx).source().to_string(),
                },
                Entry::Tool(tool) => SerializedEntry::Tool {
                    id: tool.id.clone(),
                    call: tool.call.clone(),
                    status: tool.status,
                    output: tool.output.as_ref().map(|output| output.to_string()),
                    diff: tool.diff.clone(),
                },
                Entry::Notice { text, is_error } => SerializedEntry::Notice {
                    text: text.to_string(),
                    is_error: *is_error,
                },
                Entry::Image { path } => SerializedEntry::Image { path: path.clone() },
            })
            .collect()
    }
}

fn changes_nothing(call: &ToolCall) -> bool {
    matches!(
        call,
        ToolCall::ReadFile { .. }
            | ToolCall::Search { .. }
            | ToolCall::Glob { .. }
            | ToolCall::WebFetch { .. }
            | ToolCall::WebSearch { .. }
            | ToolCall::Todo { .. }
    )
}

fn new_markdown(text: String, languages: &Arc<LanguageRegistry>, cx: &mut App) -> Entity<Markdown> {
    let languages = languages.clone();
    cx.new(|cx| Markdown::new(text.into(), Some(languages), None, cx))
}

fn deserialize_entry(
    entry: SerializedEntry,
    languages: &Arc<LanguageRegistry>,
    cx: &mut App,
) -> Entry {
    match entry {
        SerializedEntry::User {
            text,
            at,
            attachments,
            skills,
            undelivered,
        } => Entry::User {
            text: text.into(),
            at,
            attachments,
            skills,
            undelivered,
        },
        SerializedEntry::Assistant { text, at } => Entry::Assistant {
            markdown: new_markdown(text, languages, cx),
            at,
        },
        SerializedEntry::Thinking { text } => Entry::Thinking(new_markdown(text, languages, cx)),
        SerializedEntry::Tool {
            id,
            call,
            status,
            output,
            diff,
        } => Entry::Tool(ToolEntry {
            diff: diff.or_else(|| diff_for_call(&call)),
            id,
            call,
            status: if status == ToolStatus::Running {
                ToolStatus::Canceled
            } else {
                status
            },
            output: output.map(Into::into),
        }),
        SerializedEntry::Notice { text, is_error } => Entry::Notice {
            text: text.into(),
            is_error,
        },
        SerializedEntry::Image { path } => Entry::Image { path },
    }
}

pub struct Subagent {
    transcript: Transcript,
    status: Option<DoneStatus>,
    started_at: Instant,
}

impl Subagent {
    fn new() -> Self {
        Self {
            transcript: Transcript::default(),
            status: None,
            started_at: Instant::now(),
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn status(&self) -> Option<DoneStatus> {
        self.status
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }
}

#[derive(Clone)]
pub struct BackgroundTask {
    pub task_id: String,
    pub tool_use_id: Option<String>,
    pub kind: agent_harness::BackgroundTaskKind,
    pub description: String,
    pub started_at: Instant,
}

pub struct PendingQuestion {
    pub questions: Vec<UserInputQuestion>,
    responder: Option<tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>>,
}

impl PendingQuestion {
    pub fn id(&self) -> &str {
        self.questions
            .first()
            .map(|question| question.id.as_str())
            .unwrap_or_default()
    }

    /// A tool permission request from the harness, not an agent question that happens to look like one.
    fn is_tool_permission(&self) -> bool {
        self.is_permission()
            && self.questions.iter().all(|question| {
                question.options
                    == [
                        agent_harness::claude::PERMISSION_ALLOW,
                        agent_harness::claude::PERMISSION_DENY,
                    ]
            })
    }

    pub fn is_permission(&self) -> bool {
        !self.questions.is_empty()
            && self
                .questions
                .iter()
            .all(|question| question.header == agent_harness::claude::PERMISSION_HEADER)
    }
}

async fn agent_stopped_waiting(
    mut agent: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
    chat: tokio::sync::oneshot::Receiver<Vec<UserInputAnswer>>,
) -> bool {
    let answered = {
        let withdrawn = std::pin::pin!(agent.closed());
        match futures::future::select(chat, withdrawn).await {
            futures::future::Either::Left((answer, _)) => Some(answer),
            futures::future::Either::Right(_) => None,
        }
    };
    match answered {
        Some(Ok(answers)) => {
            if agent.send(answers).is_err() {
                log::debug!("agent stopped waiting for an answer");
            }
            false
        }
        Some(Err(_)) => false,
        None => true,
    }
}

enum RunInput {
    Event(Result<AgentEvent, agent_harness::HarnessError>),
    Question {
        questions: Vec<UserInputQuestion>,
        responder: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
    },
    Ended,
}

struct ActiveRun {
    steering: tokio::sync::mpsc::Sender<SteerMessage>,
    interrupt: CancellationToken,
    permission: tokio::sync::watch::Sender<PermissionMode>,
    _events: Task<()>,
}

/// One agent's result column in a fanned-out run. The prompt and its context
/// belong to the parent session; a column owns only the agent's own events.
pub struct CompareColumn {
    id: String,
    kind: AgentKind,
    label: SharedString,
    model: Option<SharedString>,
    harness: Arc<dyn Harness>,
    transcript: Transcript,
    turn_usages: Vec<TurnUsage>,
    working: bool,
    status: Option<DoneStatus>,
    native_session_id: Option<String>,
    context_tokens: Option<u64>,
    run: Option<ActiveRun>,
}

impl CompareColumn {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> AgentKind {
        self.kind
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }

    pub fn model(&self) -> Option<&SharedString> {
        self.model.as_ref()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn turn_usages(&self) -> &[TurnUsage] {
        &self.turn_usages
    }

    pub fn working(&self) -> bool {
        self.working
    }

    pub fn status(&self) -> Option<DoneStatus> {
        self.status
    }

    pub fn context_tokens(&self) -> Option<u64> {
        self.context_tokens
    }
}

pub enum SessionEvent {
    MetadataChanged,
    SettingsChanged,
    Finished { errored: bool },
    NeedsInput,
}

pub struct AgentSession {
    directory: Arc<Path>,
    working_since: Option<Instant>,
    run_failed: bool,
    harness: Arc<dyn Harness>,
    available_commands: Vec<SlashCommand>,
    restart_on_next_send: bool,
    native_fork_prompt: Option<Prompt>,
    native_fork_failed: bool,
    native_fork_errors: Vec<String>,
    metadata: SessionMetadata,
    transcript: Transcript,
    subagents: HashMap<String, Subagent>,
    columns: Vec<CompareColumn>,
    working: bool,
    compacting: bool,
    pending_retained: Vec<RetainedItem>,
    compaction_context: CompactionContext,
    background_tasks: Vec<BackgroundTask>,
    known_tasks: HashMap<String, BackgroundTask>,
    run: Option<ActiveRun>,
    prompt_after_stop: Option<Prompt>,
    user_stopped: bool,
    turn_prompts: usize,
    turn_prompt_id: Option<String>,
    editable_prompt: Option<String>,
    queue: Vec<QueuedMessage>,
    next_queue_id: u64,
    editing_queued: Option<u64>,
    deleted: bool,
    pending_questions: Vec<PendingQuestion>,
    noticed_auto_unavailable: bool,
    languages: Arc<LanguageRegistry>,
    snapshot_before_pending: bool,
    save_metadata_task: Task<()>,
    save_entries_task: Task<()>,
}

impl EventEmitter<SessionEvent> for AgentSession {}

impl AgentSession {
    fn new(
        directory: Arc<Path>,
        harness: Arc<dyn Harness>,
        metadata: SessionMetadata,
        saved: SavedTranscript,
        languages: Arc<LanguageRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (entries, saved_subagents, saved_queue, saved_columns) = match saved {
            SavedTranscript::Current {
                entries,
                subagents,
                queue,
                columns,
            } => (entries, subagents, queue, columns),
            SavedTranscript::EntriesOnly(entries) => (entries, Vec::new(), Vec::new(), Vec::new()),
        };
        let transcript = Transcript::load(entries, &languages, cx);
        let subagents = saved_subagents
            .into_iter()
            .map(|saved| {
                let subagent = Subagent {
                    transcript: Transcript::load(saved.entries, &languages, cx),
                    status: Some(saved.status.unwrap_or(DoneStatus::Interrupted)),
                    started_at: Instant::now(),
                };
                (saved.id, subagent)
            })
            .collect();
        let columns = saved_columns
            .into_iter()
            .map(|saved| CompareColumn {
                id: saved.id,
                label: saved.kind.label().into(),
                kind: saved.kind,
                model: None,
                harness: saved.kind.new_harness(),
                transcript: Transcript::load(saved.entries, &languages, cx),
                turn_usages: saved.turn_usages,
                working: false,
                status: Some(saved.status.unwrap_or(DoneStatus::Interrupted)),
                native_session_id: None,
                context_tokens: None,
                run: None,
            })
            .collect();
        Self {
            directory,
            working_since: None,
            run_failed: false,
            harness,
            available_commands: Vec::new(),
            restart_on_next_send: false,
            native_fork_prompt: None,
            native_fork_failed: false,
            native_fork_errors: Vec::new(),
            metadata,
            transcript,
            subagents,
            columns,
            working: false,
            compacting: false,
            pending_retained: Vec::new(),
            compaction_context: CompactionContext::default(),
            background_tasks: Vec::new(),
            known_tasks: HashMap::default(),
            run: None,
            prompt_after_stop: None,
            user_stopped: false,
            turn_prompts: 0,
            turn_prompt_id: None,
            editable_prompt: None,
            queue: saved_queue
                .into_iter()
                .enumerate()
                .map(|(index, prompt)| QueuedMessage {
                    id: index as u64,
                    prompt: prompt.into(),
                })
                .collect(),
            next_queue_id: u64::MAX / 2,
            editing_queued: None,
            deleted: false,
            pending_questions: Vec::new(),
            noticed_auto_unavailable: false,
            languages,
            snapshot_before_pending: true,
            save_metadata_task: Task::ready(()),
            save_entries_task: Task::ready(()),
        }
    }

    pub fn metadata(&self) -> &SessionMetadata {
        &self.metadata
    }

    pub fn kind(&self) -> AgentKind {
        self.metadata.kind
    }

    /// Slash commands the running agent advertised for this session.
    pub fn available_commands(&self) -> &[SlashCommand] {
        &self.available_commands
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn subagent(&self, id: &str) -> Option<&Subagent> {
        self.subagents.get(id)
    }

    pub fn columns(&self) -> &[CompareColumn] {
        &self.columns
    }

    pub fn column(&self, id: &str) -> Option<&CompareColumn> {
        self.columns.iter().find(|column| column.id == id)
    }

    pub fn subagent_running(&self, id: &str) -> bool {
        let Some(subagent) = self.subagents.get(id) else {
            return false;
        };
        let spawn_running = std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
            .is_some_and(|tool| tool.status == ToolStatus::Running);
        let backgrounded = self
            .background_tasks
            .iter()
            .chain(self.known_tasks.values())
            .any(|task| task.tool_use_id.as_deref() == Some(id));
        subagent.status.is_none()
            && self.run.is_some()
            && (spawn_running || backgrounded || self.working)
    }

    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if self.metadata.unseen {
            self.metadata.unseen = false;
            self.save_metadata(cx);
            cx.dismiss_system_notification(&self.metadata.id);
        }
    }

    pub fn update_metadata(&mut self, change: impl FnOnce(&mut SessionMetadata), cx: &mut Context<Self>) {
        change(&mut self.metadata);
        self.save_metadata(cx);
        cx.notify();
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_working(&self) -> bool {
        self.working || self.columns.iter().any(|column| column.working)
    }

    fn agent_activity(&self) -> Option<workspace::AgentActivity> {
        if self.deleted {
            None
        } else if !self.pending_questions.is_empty() {
            Some(workspace::AgentActivity::NeedsInput)
        } else if self.is_working() {
            Some(workspace::AgentActivity::Working)
        } else {
            None
        }
    }

    fn auto_compact_tokens(&self, cx: &App) -> Option<u64> {
        let settings = AgentChatSettings::get_global(cx);
        let limit = settings.auto_compact_tokens?;
        let window = self
            .metadata
            .context
            .as_ref()
            .and_then(|context| context.window);
        // The level is a fraction of the agent's real window so a 200K default
        // does not misconfigure a 1M-window model. Custom keeps the absolute
        // setting; the other levels are capped by it as a safety net.
        let threshold = match settings.auto_compact_mode {
            AutoCompactMode::Conservative => window.map(|window| window * 85 / 100),
            AutoCompactMode::Balanced => window.map(|window| window * 75 / 100),
            AutoCompactMode::Aggressive => window.map(|window| window * 50 / 100),
            AutoCompactMode::Custom => None,
        };
        Some(match (self.metadata.kind, threshold) {
            (AgentKind::Codex, Some(threshold)) if threshold > 0 => limit.min(threshold),
            (_, Some(threshold)) if threshold > 0 => limit.min(threshold),
            _ => limit,
        })
    }

    pub fn background_tasks(&self) -> &[BackgroundTask] {
        &self.background_tasks
    }

    pub fn tool_entry(&self, id: &str) -> Option<&ToolEntry> {
        std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
    }

    pub fn is_compacting(&self) -> bool {
        self.working && self.compacting
    }

    pub fn can_steer(&self, prompt: &Prompt) -> bool {
        // Claude reads a slash command sent into a running turn as plain text.
        self.working
            && !(self.metadata.kind == AgentKind::Claude
                && agent_harness::leading_command(&prompt.text).is_some())
    }

    pub fn working_since(&self) -> Option<Instant> {
        self.working.then_some(self.working_since).flatten()
    }

    pub fn run_failed(&self) -> bool {
        self.run_failed
    }

    pub fn pending_questions(&self) -> &[PendingQuestion] {
        &self.pending_questions
    }

    pub fn settings(&self) -> &RunSettings {
        &self.metadata.settings
    }

    pub fn context(&self) -> Option<ContextSnapshot> {
        self.metadata.context.clone()
    }

    /// Record a context snapshot on demand. The model itself lives in
    /// `metadata.settings`, which is already persisted with the session.
    pub fn capture_snapshot_now(&mut self, active_files: Vec<String>, cx: &mut Context<Self>) {
        let mut snapshot = self.metadata.context.clone().unwrap_or_default();
        snapshot.manual = true;
        snapshot.before_tokens = None;
        snapshot.captured_at = now();
        snapshot.active_files = active_files;
        snapshot.branch = self.metadata.branch.clone();
        append_snapshot(&mut self.metadata.snapshots, snapshot);
        self.save_metadata(cx);
        self.push_notice(n!("Context snapshot saved.").into(), false, cx);
        cx.notify();
    }

    /// The IDE context to attach to the next compaction, whether it is started
    /// here or by the agent itself.
    pub fn set_compaction_context(&mut self, context: CompactionContext) {
        self.compaction_context = context;
    }

    /// Sends a manual compaction through the ordinary prompt path so every
    /// harness receives its own `/compact` handling.
    pub fn compact_now(
        &mut self,
        instructions: String,
        context: CompactionContext,
        cx: &mut Context<Self>,
    ) {
        self.compaction_context = context;
        let typed = clip_chars(
            &agent_harness::view::single_line(instructions.trim()),
            MAX_SUMMARY_CHARS,
        );
        let mut retained = self.compaction_context.retained_items();
        if !typed.is_empty() {
            retained.insert(
                0,
                RetainedItem {
                    kind: RetainedKind::Task,
                    summary: typed.clone(),
                },
            );
        }
        retained.append(&mut self.pending_retained);
        retained.truncate(MAX_RETAINED_ITEMS);
        self.pending_retained = retained;
        // Codex rejects arguments to `/compact`; its snapshot still records the
        // instructions and IDE context as retained items.
        let text = if self.metadata.kind == AgentKind::Codex || typed.is_empty() {
            "/compact".to_string()
        } else {
            format!("/compact {}", agent_harness::view::single_line(instructions.trim()))
        };
        self.send_message(
            Prompt {
                text,
                title_hint: Some(t!("Compact context").to_string()),
                ..Default::default()
            },
            cx,
        );
    }

    /// Model and effort are launch flags: a change takes effect by resuming in a new process.
    pub fn update_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) {
        if self.change_settings(change, cx) {
            cx.emit(SessionEvent::SettingsChanged);
        }
    }

    /// Like `update_settings`, but not remembered as the default for new chats.
    pub fn pin_settings(&mut self, change: impl FnOnce(&mut RunSettings), cx: &mut Context<Self>) {
        let restart_on_next_send = self.restart_on_next_send;
        self.change_settings(change, cx);
        self.restart_on_next_send = restart_on_next_send;
    }

    fn change_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.metadata.settings.clone();
        change(&mut self.metadata.settings);
        if self.metadata.settings == before {
            return false;
        }
        let permission = self.metadata.settings.permission;
        if permission != before.permission {
            self.apply_permission_now(permission, cx);
        }
        self.restart_on_next_send = self.run.is_some();
        self.save_metadata(cx);
        cx.notify();
        true
    }

    pub fn queue(&self) -> &[QueuedMessage] {
        &self.queue
    }

    pub fn send_message(&mut self, prompt: impl Into<Prompt>, cx: &mut Context<Self>) {
        let mut prompt = prompt.into();
        prompt.text = prompt.text.trim().to_string();
        if prompt.is_empty() || self.deleted {
            return;
        }
        let stopping = self
            .run
            .as_ref()
            .is_some_and(|run| run.interrupt.is_cancelled());
        if self.working && self.run.is_some() && !stopping {
            if AgentChatSettings::get_global(cx).steer_while_working {
                self.deliver(prompt, cx);
            } else {
                self.enqueue(prompt, cx);
            }
            return;
        }
        if !stopping && self.has_sendable_queued() {
            self.enqueue(prompt, cx);
            if let Some(next) = self.take_next_queued() {
                self.deliver(next.prompt, cx);
            }
            return;
        }
        self.deliver(prompt, cx);
    }

    fn has_sendable_queued(&self) -> bool {
        self.queue
            .iter()
            .any(|queued| Some(queued.id) != self.editing_queued)
    }

    fn take_next_queued(&mut self) -> Option<QueuedMessage> {
        let index = self
            .queue
            .iter()
            .position(|queued| Some(queued.id) != self.editing_queued)?;
        Some(self.queue.remove(index))
    }

    fn enqueue(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.next_queue_id += 1;
        self.queue.push(QueuedMessage {
            id: self.next_queue_id,
            prompt,
        });
        self.save_entries(cx);
        cx.notify();
    }

    fn take_queued(&mut self, id: u64) -> Option<(usize, Prompt)> {
        let index = self.queue.iter().position(|queued| queued.id == id)?;
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        Some((index, self.queue.remove(index).prompt))
    }

    pub fn steer_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some((_, prompt)) = self.take_queued(id) {
            self.deliver(prompt, cx);
        }
    }

    pub fn send_queued_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((_, prompt)) = self.take_queued(id) else {
            return;
        };
        if self.working
            && let Some(run) = &self.run
        {
            run.interrupt.cancel();
        }
        self.deliver(prompt, cx);
    }

    pub fn remove_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.take_queued(id).is_some() {
            self.save_entries(cx);
            cx.notify();
        }
    }

    pub fn move_queued(&mut self, id: u64, to_index: usize, cx: &mut Context<Self>) {
        let Some(from) = self.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        let queued = self.queue.remove(from);
        let to_index = to_index.min(self.queue.len());
        self.queue.insert(to_index, queued);
        self.save_entries(cx);
        cx.notify();
    }

    pub fn editing_queued(&self) -> Option<u64> {
        self.editing_queued
    }

    pub fn begin_queued_edit(&mut self, id: u64, cx: &mut Context<Self>) -> Option<Prompt> {
        let queued = self.queue.iter().find(|queued| queued.id == id)?;
        let prompt = queued.prompt.clone();
        self.editing_queued = Some(id);
        cx.notify();
        Some(prompt)
    }

    pub fn finish_queued_edit(
        &mut self,
        id: u64,
        edited: Option<Prompt>,
        cx: &mut Context<Self>,
    ) {
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        if let Some(prompt) = edited.filter(|prompt| !prompt.is_empty()) {
            match self.queue.iter_mut().find(|queued| queued.id == id) {
                Some(queued) => queued.prompt = prompt,
                None => self.enqueue(prompt, cx),
            }
            self.save_entries(cx);
        }
        cx.notify();
    }

    /// The last message, once the user stops its turn before the agent changed anything.
    pub fn editable_message(&self) -> Option<usize> {
        if self.editable_prompt.is_none() || self.working {
            return None;
        }
        let index = self.last_user_index()?;
        self.transcript.entries[index + 1..]
            .iter()
            .all(|entry| match entry {
                Entry::Tool(tool) => changes_nothing(&tool.call),
                _ => true,
            })
            .then_some(index)
    }

    pub fn edit_last_message(&mut self, cx: &mut Context<Self>) -> Option<Prompt> {
        let index = self.editable_message()?;
        let Some(Entry::User {
            text,
            attachments,
            skills,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return None;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
            title_hint: None,
        };
        self.transcript.entries.truncate(index);
        self.transcript.text_block_open = false;
        self.metadata.dropped_prompt = self.editable_prompt.take();
        // The first message is on its way back to the composer, so its title goes with it.
        if self.last_user_index().is_none() && self.metadata.title_source == Some(TitleSource::Auto)
        {
            self.metadata.title.clear();
        }
        self.save_metadata(cx);
        self.save_entries(cx);
        cx.notify();
        Some(prompt)
    }

    /// Names the chat after its first message. Only a title the app wrote itself
    /// may be replaced: a name from the user, a name an agent wrote, and a title
    /// saved before titles had a source all stay as they are.
    fn retitle_from_first_message(&mut self, prompt: &Prompt) {
        if self.metadata.title_source != Some(TitleSource::Auto) || !self.metadata.title.is_empty()
        {
            return;
        }
        self.metadata.title = if prompt.title_hint.is_some() {
            title_for_prompt(prompt)
        } else {
            title_from(&prompt.text)
        };
        self.metadata.title_source = Some(TitleSource::Auto);
    }

    fn last_user_index(&self) -> Option<usize> {
        self.transcript
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
    }

    pub fn retry_undelivered(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Entry::User {
            text,
            attachments,
            skills,
            undelivered: true,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
            title_hint: None,
        };
        let notices = self.transcript.entries[index + 1..]
            .iter()
            .take_while(|entry| matches!(entry, Entry::Notice { is_error: true, .. }))
            .count();
        self.transcript.entries.drain(index..=index + notices);
        self.send_message(prompt, cx);
    }

    fn deliver(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        let stopping = self
            .run
            .as_ref()
            .is_some_and(|run| run.interrupt.is_cancelled());
        let is_command = |prompt: &Prompt| agent_harness::leading_command(&prompt.text).is_some();
        let steering_command = self.run.is_some() && !stopping && !self.can_steer(&prompt);
        // Merging would turn the other message into the command's arguments.
        let merging_command = stopping
            && self
                .prompt_after_stop
                .as_ref()
                .is_some_and(|pending| is_command(pending) || is_command(&prompt));
        if self.working && (steering_command || merging_command) {
            self.next_queue_id += 1;
            self.queue.insert(
                0,
                QueuedMessage {
                    id: self.next_queue_id,
                    prompt,
                },
            );
            self.save_entries(cx);
            cx.notify();
            return;
        }
        self.user_stopped = false;
        self.editable_prompt = None;
        let new_turn = !self.working;
        if (self.restart_on_next_send || self.metadata.dropped_prompt.is_some()) && !self.working {
            self.run = None;
            self.restart_on_next_send = false;
        }
        if self.metadata.title.is_empty() {
            self.retitle_from_first_message(&prompt);
        }
        self.transcript.push_user(
            prompt.text.clone(),
            prompt.attachments.clone(),
            prompt.skills.clone(),
        );
        if !self.working {
            self.working_since = Some(Instant::now());
        }
        self.working = true;
        self.run_failed = false;
        self.metadata.outcome = None;
        self.touch(cx);

        if let Some(run) = &self.run {
            if run.interrupt.is_cancelled() {
                match &mut self.prompt_after_stop {
                    Some(pending) => pending.merge(prompt),
                    None => self.prompt_after_stop = Some(prompt),
                }
                cx.notify();
                return;
            }
            let steer = SteerMessage {
                prompt: prompt.text.clone(),
                message_id: None,
                attachments: attachment_paths(&prompt.attachments),
                skills: prompt.skills.clone(),
            };
            if run.steering.try_send(steer).is_ok() {
                if new_turn {
                    self.turn_prompts = 1;
                    self.turn_prompt_id = None;
                } else {
                    self.turn_prompts += 1;
                }
                cx.notify();
                return;
            }
            self.run = None;
        }
        self.start_run(prompt, cx);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.prompt_after_stop = None;
        self.user_stopped = true;
        let primary_running = self.run.is_some();
        if let Some(run) = &self.run {
            run.interrupt.cancel();
        }
        self.stop_columns(cx);
        if !primary_running {
            self.working = false;
            cx.notify();
        }
    }

    pub fn stop_columns(&mut self, cx: &mut Context<Self>) {
        if self.columns.is_empty() {
            return;
        }
        for column in &mut self.columns {
            if let Some(run) = column.run.take() {
                run.interrupt.cancel();
            }
            if column.working || column.status.is_none() {
                column.status = Some(DoneStatus::Interrupted);
            }
            column.working = false;
            column.transcript.cancel_running_tools();
        }
        self.save_entries(cx);
        cx.notify();
    }

    pub fn answer(&mut self, id: &str, answers: Vec<UserInputAnswer>, cx: &mut Context<Self>) {
        let Some(index) = self
            .pending_questions
            .iter()
            .position(|pending| pending.id() == id)
        else {
            return;
        };
        let mut pending = self.pending_questions.remove(index);
        cx.dismiss_system_notification(&self.metadata.id);
        if let Some(responder) = pending.responder.take()
            && responder.send(answers).is_err()
        {
            log::debug!("agent stopped waiting for an answer");
        }
        cx.notify();
    }

    fn drop_withdrawn_questions(&mut self, cx: &mut Context<Self>) {
        let before = self.pending_questions.len();
        self.pending_questions.retain(|pending| {
            !pending
                .responder
                .as_ref()
                .is_some_and(tokio::sync::oneshot::Sender::is_closed)
        });
        if self.pending_questions.len() == before {
            return;
        }
        if self.pending_questions.is_empty() {
            cx.dismiss_system_notification(&self.metadata.id);
        }
        cx.notify();
    }

    fn apply_permission_now(&mut self, permission: PermissionMode, cx: &mut Context<Self>) {
        if let Some(run) = &self.run {
            run.permission.send_replace(permission);
        }
        if self.skips_prompts() {
            let waiting: Vec<String> = self
                .pending_questions
                .iter()
                .filter(|pending| pending.is_tool_permission())
                .map(|pending| pending.id().to_string())
                .collect();
            for id in waiting {
                self.answer_permission(&id, true, cx);
            }
        } else if self.working && self.kind() != AgentKind::Claude {
            let notice = i18n::format(
                SharedString::new_static(KEEPS_LIMITS_NOTICE),
                &[("agent", &self.kind().label())],
            );
            self.push_notice(notice.to_string(), false, cx);
        }
    }

    fn skips_prompts(&self) -> bool {
        self.metadata
            .settings
            .permission
            .for_harness(self.kind().harness_id())
            .skips_prompts()
    }

    pub fn answer_permission(&mut self, id: &str, allow: bool, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pending_questions
            .iter()
            .find(|pending| pending.id() == id)
        else {
            return;
        };
        let label = if allow {
            agent_harness::claude::PERMISSION_ALLOW
        } else {
            agent_harness::claude::PERMISSION_DENY
        };
        let answers = pending
            .questions
            .iter()
            .map(|question| UserInputAnswer {
                question_id: question.id.clone(),
                labels: vec![label.to_string()],
            })
            .collect();
        self.answer(id, answers, cx);
    }

    /// Copies the worktree's dirty files around a session boundary, so edits made
    /// by an agent with no commit behind them can be put back. The copy runs on
    /// the background executor and never blocks the chat.
    fn snapshot_session_boundary(
        &mut self,
        kind: session_snapshots::SnapshotKind,
        cx: &mut Context<Self>,
    ) {
        // One "before" snapshot per chat: later messages continue the same session.
        if kind == session_snapshots::SnapshotKind::BeforeSession
            && !std::mem::take(&mut self.snapshot_before_pending)
        {
            return;
        }
        let request = session_snapshots::CaptureRequest {
            root: self.metadata.cwd.clone(),
            session_id: self.metadata.id.clone(),
            session_title: self.metadata.title.clone(),
            kind,
        };
        session_snapshots::capture_session_boundary(cx, request);
    }

    fn start_run(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.snapshot_session_boundary(session_snapshots::SnapshotKind::BeforeSession, cx);
        self.restart_on_next_send = false;
        self.turn_prompts = 1;
        self.turn_prompt_id = None;
        let drop_prompt = self.metadata.dropped_prompt.take();
        if drop_prompt.is_some() {
            self.save_metadata(cx);
        }
        let harness = self.harness.clone();
        if self.metadata.native_session_id.is_none() {
            self.metadata.context = None;
        }
        let fork = self
            .metadata
            .native_session_id
            .is_none()
            .then(|| self.metadata.fork_source.clone())
            .flatten();
        self.native_fork_prompt = fork.is_some().then(|| prompt.clone());
        self.native_fork_errors.clear();
        let text = match self.metadata.fork_context.take() {
            context if fork.is_some() => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
            Some(context) if agent_harness::leading_command(&prompt.text).is_none() => {
                self.save_metadata(cx);
                format!(
                    "Continue this conversation using the following prior conversation as context.\n<conversation>\n{context}\n</conversation>\n\n{}",
                    prompt.text
                )
            }
            context => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
        };
        let settings = self.metadata.settings.clone();
        let request = RunRequest {
            prompt: text,
            attachments: attachment_paths(&prompt.attachments),
            skills: prompt.skills.clone(),
            model: settings.model,
            reasoning: settings.reasoning,
            model_options: settings.options,
            cwd: self.metadata.cwd.to_string_lossy().into_owned(),
            permission: settings.permission,
            resume: self.metadata.native_session_id.clone(),
            fork,
            deepseek_api_key: AgentChatSettings::get_global(cx).deepseek_api_key.clone(),
            mcp_servers: Vec::new(),
            auto_compact_tokens: self.auto_compact_tokens(cx),
            chrome: AgentChatSettings::get_global(cx).claude_in_chrome,
            drop_prompt,
            ephemeral: false,
        };
        let (steering_tx, steering_rx) = tokio::sync::mpsc::channel(32);
        let interrupt = CancellationToken::new();
        let (permission_tx, permission_rx) = tokio::sync::watch::channel(settings.permission);
        let (question_tx, question_rx) = futures::channel::mpsc::unbounded::<(
            Vec<UserInputQuestion>,
            tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        )>();
        let controls = RunControls {
            request_input: Box::new(move |questions| {
                let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                if question_tx.unbounded_send((questions, answer_tx)).is_err() {
                    log::debug!("agent asked a question after its chat closed");
                }
                answer_rx
            }),
            steering: steering_rx,
            interrupt: interrupt.clone(),
            permission: permission_rx,
        };

        let mcp_candidates = extension_mcp_candidates(cx);
        let run = spawn_agent_work(cx, async move {
            let mut request = request;
            request.mcp_servers = resolve_extension_mcp_servers(mcp_candidates).await;
            harness.run(request, controls).await
        });
        let events = cx.spawn(async move |this, cx| {
            let stream = match run.await {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    this.update(cx, |this, cx| this.fail_run(error.to_string(), cx))
                        .log_err();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| this.fail_run(error.to_string(), cx))
                        .log_err();
                    return;
                }
            };
            let events = stream
                .map(RunInput::Event)
                .chain(futures::stream::iter([RunInput::Ended]));
            let questions = question_rx.map(|(questions, responder)| RunInput::Question {
                questions,
                responder,
            });
            let mut inputs = futures::stream::select(events, questions);
            while let Some(input) = inputs.next().await {
                let update = match input {
                    RunInput::Event(Ok(event)) => {
                        this.update(cx, |this, cx| this.apply_event(event, cx))
                    }
                    RunInput::Event(Err(error)) => {
                        this.update(cx, |this, cx| this.push_notice(error.to_string(), true, cx))
                    }
                    RunInput::Question {
                        questions,
                        responder,
                    } => {
                        let (relay_tx, relay_rx) = tokio::sync::oneshot::channel();
                        cx.spawn({
                            let this = this.clone();
                            async move |cx| {
                                if agent_stopped_waiting(responder, relay_rx).await {
                                    this.update(cx, |this, cx| this.drop_withdrawn_questions(cx))
                                        .log_err();
                                }
                            }
                        })
                        .detach();
                        this.update(cx, |this, cx| this.push_question(questions, relay_tx, cx))
                    }
                    RunInput::Ended => break,
                };
                if update.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| this.run_ended(cx)).log_err();
        });
        self.run = Some(ActiveRun {
            steering: steering_tx,
            interrupt,
            permission: permission_tx,
            _events: events,
        });
        cx.notify();
    }

    /// Runs one shared prompt in several agents, each in its own result column.
    pub fn fan_out(&mut self, prompt: Prompt, kinds: Vec<AgentKind>, cx: &mut Context<Self>) {
        let harnesses = kinds.iter().copied().map(AgentKind::new_harness).collect();
        self.fan_out_with_harnesses(prompt, kinds, harnesses, cx);
    }

    fn fan_out_with_harnesses(
        &mut self,
        prompt: Prompt,
        kinds: Vec<AgentKind>,
        harnesses: Vec<Arc<dyn Harness>>,
        cx: &mut Context<Self>,
    ) {
        let settings = self.metadata.settings.clone();
        let cwd = self.metadata.cwd.to_string_lossy().into_owned();
        let deepseek_api_key = AgentChatSettings::get_global(cx).deepseek_api_key.clone();
        let auto_compact_tokens = self.auto_compact_tokens(cx);
        let chrome = AgentChatSettings::get_global(cx).claude_in_chrome;
        for (kind, harness) in kinds.into_iter().zip(harnesses) {
            let id = uuid::Uuid::new_v4().to_string();
            let mut column = CompareColumn {
                id: id.clone(),
                kind,
                label: kind.label().into(),
                model: None,
                harness,
                transcript: Transcript::default(),
                turn_usages: Vec::new(),
                working: true,
                status: None,
                native_session_id: None,
                context_tokens: None,
                run: None,
            };
            column.transcript.push_user(
                prompt.text.clone(),
                prompt.attachments.clone(),
                prompt.skills.clone(),
            );
            let request = RunRequest {
                prompt: prompt.text.clone(),
                attachments: attachment_paths(&prompt.attachments),
                skills: prompt.skills.clone(),
                model: None,
                reasoning: None,
                model_options: serde_json::Map::new(),
                cwd: cwd.clone(),
                permission: settings.permission,
                resume: None,
                fork: None,
                deepseek_api_key: deepseek_api_key.clone(),
                mcp_servers: Vec::new(),
                auto_compact_tokens,
                chrome,
                drop_prompt: None,
                ephemeral: false,
            };
            let (steering_tx, steering_rx) = tokio::sync::mpsc::channel(32);
            let interrupt = CancellationToken::new();
            let (permission_tx, permission_rx) = tokio::sync::watch::channel(settings.permission);
            let controls = RunControls {
                // A column has no question UI of its own; answer with no choices
                // rather than leaving the harness waiting for the shared composer.
                request_input: Box::new(|_questions| {
                    let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                    if answer_tx.send(Vec::new()).is_err() {
                        log::debug!("agent stopped waiting for an answer");
                    }
                    answer_rx
                }),
                steering: steering_rx,
                interrupt: interrupt.clone(),
                permission: permission_rx,
            };
            let harness = column.harness.clone();
            let work = spawn_agent_work(cx, async move { harness.run(request, controls).await });
            let events = cx.spawn(async move |this, cx| {
                let mut stream = match work.await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        this.update(cx, |this, cx| {
                            this.fail_column(&id, error.to_string(), cx)
                        })
                        .log_err();
                        return;
                    }
                    Err(error) => {
                        this.update(cx, |this, cx| {
                            this.fail_column(&id, error.to_string(), cx)
                        })
                        .log_err();
                        return;
                    }
                };
                while let Some(event) = stream.next().await {
                    let update = match event {
                        Ok(event) => {
                            this.update(cx, |this, cx| this.apply_column_event(&id, event, cx))
                        }
                        Err(error) => this.update(cx, |this, cx| {
                            this.column_notice(&id, error.to_string(), cx)
                        }),
                    };
                    if update.is_err() {
                        return;
                    }
                }
                this.update(cx, |this, cx| this.column_stream_ended(&id, cx))
                    .log_err();
            });
            column.run = Some(ActiveRun {
                steering: steering_tx,
                interrupt,
                permission: permission_tx,
                _events: events,
            });
            self.columns.push(column);
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn apply_column_event(&mut self, column_id: &str, event: AgentEvent, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        {
            let Some(column) = self.columns.iter_mut().find(|column| column.id == column_id)
            else {
                return;
            };
            match event {
                AgentEvent::SessionStarted {
                    session_id, model, ..
                } => {
                    if !session_id.is_empty() {
                        column.native_session_id = Some(session_id);
                    }
                    if !model.is_empty() {
                        column.model = Some(model.into());
                    }
                }
                AgentEvent::TextDelta { text } => {
                    column
                        .transcript
                        .append_text(&text, false, &languages, cx);
                }
                AgentEvent::ReasoningDelta { text } => {
                    column
                        .transcript
                        .append_text(&text, true, &languages, cx);
                }
                AgentEvent::AssistantMessageCompleted { .. } => {
                    column.transcript.text_block_open = false;
                }
                AgentEvent::ToolCall { id, call } => {
                    column.transcript.start_tool(id, call);
                }
                AgentEvent::ToolResult {
                    id,
                    is_error,
                    output,
                    diff,
                } => {
                    column
                        .transcript
                        .finish_tool(&id, is_error, output, diff);
                }
                AgentEvent::ContextUsage { tokens, .. } => {
                    column.context_tokens = tokens;
                }
                AgentEvent::Usage {
                    input_tokens,
                    output_tokens,
                } => {
                    if let Some(usage) = column.turn_usages.last_mut() {
                        usage.input_tokens = usage.input_tokens.saturating_add(input_tokens);
                        usage.output_tokens = usage.output_tokens.saturating_add(output_tokens);
                    } else {
                        column.turn_usages.push(TurnUsage {
                            turn: 0,
                            input_tokens,
                            output_tokens,
                        });
                    }
                }
                AgentEvent::Error { message } => {
                    column.transcript.push_notice(message, true);
                }
                AgentEvent::Done {
                    status,
                    session_id,
                    ..
                } => {
                    if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
                        column.native_session_id = Some(session_id);
                    }
                    column.working = false;
                    column.status = Some(status);
                    column.transcript.text_block_open = false;
                    column.transcript.cancel_running_tools();
                }
                _ => {}
            }
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn column_notice(&mut self, column_id: &str, message: String, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            column.transcript.push_notice(message, true);
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn fail_column(&mut self, column_id: &str, message: String, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            column.transcript.push_notice(message, true);
            column.working = false;
            column.status = Some(DoneStatus::Errored);
            column.run = None;
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn column_stream_ended(&mut self, column_id: &str, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            if column.working && column.status.is_none() {
                column.status = Some(DoneStatus::Interrupted);
            }
            column.working = false;
            column.transcript.cancel_running_tools();
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn fail_run(&mut self, message: String, cx: &mut Context<Self>) {
        if self.native_fork_pending() {
            log::warn!(
                "native fork failed, sending the conversation as context instead: {message}"
            );
            self.native_fork_failed = true;
            self.run_ended(cx);
            return;
        }
        self.run_failed = true;
        if let Some(Entry::User { undelivered, .. }) = self.transcript.entries.last_mut() {
            *undelivered = true;
        }
        self.push_notice(message, true, cx);
        self.run_ended(cx);
    }

    fn native_fork_pending(&self) -> bool {
        self.native_fork_prompt.is_some() && self.metadata.native_session_id.is_none()
    }

    fn run_ended(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.background_tasks.clear();
        self.known_tasks.clear();
        self.pending_questions.clear();
        self.cancel_running_tools();
        for subagent in self.subagents.values_mut() {
            subagent.transcript.cancel_running_tools();
            subagent.status.get_or_insert(DoneStatus::Interrupted);
        }
        self.save_entries(cx);
        if std::mem::take(&mut self.native_fork_failed)
            && let Some(prompt) = self.native_fork_prompt.take()
            && !self.deleted
        {
            self.native_fork_errors.clear();
            self.metadata.fork_source = None;
            self.save_metadata(cx);
            self.working = true;
            self.start_run(prompt, cx);
            cx.notify();
            return;
        }
        match self.prompt_after_stop.take() {
            Some(prompt) if !self.deleted => {
                self.working = true;
                self.working_since = Some(Instant::now());
                self.start_run(prompt, cx);
            }
            _ => {
                self.working = false;
                if !self.user_stopped {
                    self.send_next_queued(cx);
                }
            }
        }
        cx.notify();
    }

    fn send_next_queued(&mut self, cx: &mut Context<Self>) {
        if self.working || self.deleted {
            return;
        }
        if let Some(next) = self.take_next_queued() {
            self.deliver(next.prompt, cx);
        }
    }

    fn close_for_deletion(&mut self, cx: &mut Context<Self>) -> Vec<Task<()>> {
        self.deleted = true;
        self.run = None;
        for column in &mut self.columns {
            column.run = None;
        }
        self.prompt_after_stop = None;
        self.pending_questions.clear();
        self.working = false;
        cx.notify();
        vec![
            std::mem::replace(&mut self.save_metadata_task, Task::ready(())),
            std::mem::replace(&mut self.save_entries_task, Task::ready(())),
        ]
    }

    fn push_question(
        &mut self,
        questions: Vec<UserInputQuestion>,
        responder: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        cx: &mut Context<Self>,
    ) {
        if questions.is_empty() {
            if responder.send(Vec::new()).is_err() {
                log::debug!("agent stopped waiting for an answer");
            }
            return;
        }
        let pending = PendingQuestion {
            questions,
            responder: Some(responder),
        };
        // The harness may have asked just before the switch to a mode that skips prompts.
        let approve = pending.is_tool_permission() && self.skips_prompts();
        let id = pending.id().to_string();
        self.pending_questions.push(pending);
        if approve {
            self.answer_permission(&id, true, cx);
            return;
        }
        cx.emit(SessionEvent::NeedsInput);
        cx.notify();
    }

    fn apply_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::SessionStarted { session_id, .. } => {
                if !session_id.is_empty() {
                    self.set_native_session_id(session_id, cx);
                }
            }
            AgentEvent::PermissionModeReported { mode } => {
                let asked_for_auto = self.metadata.kind == AgentKind::Claude
                    && self.metadata.settings.permission == PermissionMode::Auto;
                if asked_for_auto && mode != "auto" && !self.noticed_auto_unavailable {
                    self.noticed_auto_unavailable = true;
                    self.push_notice(
                        n!(
                            "Auto mode isn't available here, so Claude will ask before acting. It's off with fast mode, and on some plans and models."
                        )
                        .into(),
                        false,
                        cx,
                    );
                }
            }
            AgentEvent::TextDelta { text } => {
                self.resume_working();
                self.append_text(&text, false, cx)
            }
            AgentEvent::ReasoningDelta { text } => {
                self.resume_working();
                self.append_text(&text, true, cx)
            }
            AgentEvent::AssistantMessageCompleted { .. } => self.transcript.text_block_open = false,
            AgentEvent::Steered { .. } => {
                self.transcript.text_block_open = false;
                self.resume_working();
            }
            AgentEvent::ToolCall { id, call } => {
                self.resume_working();
                if call.is_subagent_spawn() {
                    self.subagents.entry(id.clone()).or_insert_with(Subagent::new);
                }
                self.transcript.start_tool(id, call);
                self.save_entries(cx);
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                diff,
            } => {
                self.transcript.finish_tool(&id, is_error, output, diff);
                self.save_entries(cx);
            }
            AgentEvent::Error { message } if self.native_fork_pending() => {
                self.native_fork_errors.push(message);
            }
            AgentEvent::Error { message } => self.push_notice(message, true, cx),
            AgentEvent::Done {
                status: DoneStatus::Errored,
                error,
                ..
            } if self.native_fork_pending() => {
                log::warn!(
                    "native fork failed, sending the conversation as context instead: {error:?} {:?}",
                    self.native_fork_errors
                );
                self.native_fork_failed = true;
            }
            AgentEvent::Done {
                status,
                error,
                session_id,
                ..
            } => {
                if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
                    self.set_native_session_id(session_id, cx);
                }
                self.working = self.prompt_after_stop.is_some();
                self.compacting = false;
                self.transcript.text_block_open = false;
                self.cancel_running_tools();
                self.snapshot_session_boundary(session_snapshots::SnapshotKind::AfterSession, cx);
                match status {
                    DoneStatus::Completed => {
                        self.metadata.outcome = Some(ChatOutcome::Completed);
                        self.metadata.unseen = true;
                        cx.emit(SessionEvent::Finished { errored: false });
                    }
                    DoneStatus::Interrupted => {
                        if self.user_stopped && self.turn_prompts == 1 {
                            self.editable_prompt = self.turn_prompt_id.clone();
                        }
                    }
                    DoneStatus::Errored => {
                        self.run_failed = true;
                        self.metadata.outcome = Some(ChatOutcome::Errored);
                        self.metadata.unseen = true;
                        cx.emit(SessionEvent::Finished { errored: true });
                        self.push_notice(
                            error.unwrap_or_else(|| n!("The agent stopped with an error.").into()),
                            true,
                            cx,
                        )
                    }
                }
                self.touch(cx);
                if status == DoneStatus::Completed {
                    self.request_smart_title(false, cx);
                }
                if status != DoneStatus::Interrupted {
                    self.send_next_queued(cx);
                }
            }
            AgentEvent::PromptRecorded { id } => {
                self.turn_prompt_id.get_or_insert(id);
            }
            AgentEvent::TitleChanged { title } => self.adopt_agent_title(&title, cx),
            AgentEvent::GeneratedImage { path, .. } => {
                self.transcript.text_block_open = false;
                self.transcript.entries.push(Entry::Image { path: path.into() });
                self.save_entries(cx);
            }
            AgentEvent::Compacting { active } => {
                if active {
                    self.resume_working();
                    let settings = AgentChatSettings::get_global(cx);
                    let mode = settings.auto_compact_mode;
                    let snapshot = self.metadata.context.get_or_insert_default();
                    snapshot.compact_mode = Some(compact_mode_for(mode));
                    snapshot.trigger_fraction = compact_mode_trigger_fraction(mode);
                    snapshot.active_files = self.compaction_context.active_files.clone();
                    snapshot.branch = self
                        .compaction_context
                        .branch
                        .clone()
                        .or_else(|| self.metadata.branch.clone());
                    if self.pending_retained.is_empty() {
                        self.pending_retained = self.compaction_context.retained_items();
                    }
                }
                self.compacting = active;
            }
            AgentEvent::TaskStarted {
                task_id,
                tool_use_id,
                kind,
                description,
            } => {
                let started_at = self
                    .known_tasks
                    .get(&task_id)
                    .or_else(|| {
                        self.background_tasks
                            .iter()
                            .find(|task| task.task_id == task_id)
                    })
                    .map_or_else(Instant::now, |task| task.started_at);
                if let Some(live) = self
                    .background_tasks
                    .iter_mut()
                    .find(|task| task.task_id == task_id)
                {
                    if live.tool_use_id.is_none() {
                        live.tool_use_id = tool_use_id.clone();
                    }
                    if live.description.trim().is_empty() {
                        live.description = description.clone();
                    }
                }
                self.known_tasks.insert(
                    task_id.clone(),
                    BackgroundTask {
                        task_id,
                        tool_use_id,
                        kind,
                        description,
                        started_at,
                    },
                );
            }
            AgentEvent::TaskFinished { task_id, .. } => {
                self.known_tasks.remove(&task_id);
                self.background_tasks.retain(|task| task.task_id != task_id);
            }
            AgentEvent::BackgroundTasksChanged { tasks } => {
                let previous = std::mem::take(&mut self.background_tasks);
                self.background_tasks = tasks
                    .into_iter()
                    .map(|info| {
                        let known = self
                            .known_tasks
                            .get(&info.task_id)
                            .or_else(|| previous.iter().find(|task| task.task_id == info.task_id));
                        BackgroundTask {
                            tool_use_id: known.and_then(|task| task.tool_use_id.clone()),
                            started_at: known.map_or_else(Instant::now, |task| task.started_at),
                            description: if info.description.trim().is_empty() {
                                known.map(|task| task.description.clone()).unwrap_or_default()
                            } else {
                                info.description
                            },
                            kind: info.kind,
                            task_id: info.task_id,
                        }
                    })
                    .collect();
            }
            AgentEvent::Compacted { tokens, manual } => {
                self.compacting = false;
                // After /compact the Claude process keeps the old history in memory; a resume loads the new one.
                if manual && self.metadata.kind == AgentKind::Claude {
                    self.restart_on_next_send = true;
                }
                let mut context = self.metadata.context.take().unwrap_or_default();
                context.before_tokens = context.tokens;
                context.manual = manual;
                context.captured_at = now();
                if context.retained.is_empty() {
                    context.retained = std::mem::take(&mut self.pending_retained);
                }
                if tokens.is_some() {
                    context.tokens = tokens;
                }
                self.metadata.context = Some(bounded_snapshot(context));
                append_snapshot(
                    &mut self.metadata.snapshots,
                    self.metadata.context.clone().unwrap_or_default(),
                );
                self.save_metadata(cx);
                self.push_notice(n!("Context compacted.").into(), false, cx);
            }
            AgentEvent::ContextUsage { tokens, window } => {
                let mut context = self.metadata.context.take().unwrap_or_default();
                if tokens.is_some() {
                    context.tokens = tokens;
                }
                if let Some(window) = window.filter(|window| *window > 0) {
                    context.window = Some(window);
                }
                if self.metadata.context.as_ref() != Some(&context) {
                    self.metadata.context = Some(context);
                    self.save_metadata(cx);
                }
            }
            AgentEvent::AvailableCommands { commands } => {
                self.available_commands = commands;
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
            } => {
                let turn = self
                    .transcript
                    .entries
                    .iter()
                    .filter(|entry| matches!(entry, Entry::User { .. }))
                    .count()
                    .saturating_sub(1);
                if let Some(usage) = self
                    .metadata
                    .turn_usages
                    .last_mut()
                    .filter(|usage| usage.turn == turn)
                {
                    usage.input_tokens = input_tokens;
                    usage.output_tokens = output_tokens;
                } else {
                    self.metadata.turn_usages.push(TurnUsage {
                        turn,
                        input_tokens,
                        output_tokens,
                    });
                }
                self.save_metadata(cx);
            }
            AgentEvent::InputRequested { .. }
            | AgentEvent::InputResolved { .. }
            | AgentEvent::UserMessage { .. } => {}
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } => self.apply_subagent_event(parent_tool_use_id, *event, cx),
        }
        cx.notify();
    }

    /// The agent can start a turn on its own after a background command or subagent finishes.
    fn resume_working(&mut self) {
        if !self.working {
            self.editable_prompt = None;
            self.working = true;
            self.working_since = Some(Instant::now());
        }
    }

    fn apply_subagent_event(&mut self, parent: String, event: AgentEvent, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        let subagent = self.subagents.entry(parent).or_insert_with(Subagent::new);
        let transcript = &mut subagent.transcript;
        match event {
            AgentEvent::UserMessage { text } => transcript.push_user(text, Vec::new(), Vec::new()),
            AgentEvent::TextDelta { text } => transcript.append_text(&text, false, &languages, cx),
            AgentEvent::ReasoningDelta { text } => {
                transcript.append_text(&text, true, &languages, cx)
            }
            AgentEvent::AssistantMessageCompleted { .. } | AgentEvent::Steered { .. } => {
                transcript.text_block_open = false
            }
            AgentEvent::ToolCall { id, call } => transcript.start_tool(id, call),
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                diff,
            } => transcript.finish_tool(&id, is_error, output, diff),
            AgentEvent::Error { message } => transcript.push_notice(message, true),
            AgentEvent::Done { status, error, .. } => {
                transcript.cancel_running_tools();
                transcript.text_block_open = false;
                if let Some(error) = error.filter(|_| status == DoneStatus::Errored) {
                    transcript.push_notice(error, true);
                }
                subagent.status = Some(status);
            }
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } => return self.apply_subagent_event(parent_tool_use_id, *event, cx),
            _ => return,
        }
        self.save_entries(cx);
    }

    fn load_external_history(
        &mut self,
        events: Vec<AgentEvent>,
        source: String,
        cx: &mut Context<Self>,
    ) {
        let languages = self.languages.clone();
        for event in events {
            let transcript = &mut self.transcript;
            match event {
                AgentEvent::UserMessage { text } => {
                    transcript.push_user(text, Vec::new(), Vec::new())
                }
                AgentEvent::TextDelta { text } => {
                    transcript.append_text(&text, false, &languages, cx)
                }
                AgentEvent::ReasoningDelta { text } => {
                    transcript.append_text(&text, true, &languages, cx)
                }
                AgentEvent::AssistantMessageCompleted { .. } => transcript.text_block_open = false,
                AgentEvent::ToolCall { id, call } => transcript.start_tool(id, call),
                AgentEvent::ToolResult {
                    id,
                    is_error,
                    output,
                    diff,
                } => transcript.finish_tool(&id, is_error, output, diff),
                AgentEvent::Error { message } => transcript.push_notice(message, true),
                AgentEvent::Subagent {
                    parent_tool_use_id,
                    event,
                } => self.apply_subagent_event(parent_tool_use_id, *event, cx),
                _ => {}
            }
        }
        self.cancel_running_tools();
        for subagent in self.subagents.values_mut() {
            subagent.transcript.cancel_running_tools();
            subagent.status.get_or_insert(DoneStatus::Completed);
        }
        self.metadata.fork_context = fork_context(&self.transcript.serialize(cx));
        let notice = i18n::format(
            SharedString::new_static(CONTINUED_NOTICE),
            &[("source", &source)],
        );
        self.transcript.push_notice(notice.to_string(), false);
        self.save_metadata(cx);
        self.save_entries(cx);
        cx.notify();
    }

    fn append_text(&mut self, text: &str, thinking: bool, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        self.transcript.append_text(text, thinking, &languages, cx);
        self.save_entries(cx);
    }

    fn push_notice(&mut self, text: String, is_error: bool, cx: &mut Context<Self>) {
        self.transcript.push_notice(text, is_error);
        self.save_entries(cx);
        cx.notify();
    }

    fn cancel_running_tools(&mut self) {
        self.transcript.cancel_running_tools();
    }

    /// Replaces the title taken from the first message, but never one the user typed.
    fn adopt_agent_title(&mut self, title: &str, cx: &mut Context<Self>) {
        if self.metadata.title_source != Some(TitleSource::Auto) {
            return;
        }
        let title = agent_title(title);
        if title.is_empty() || title == self.metadata.title {
            return;
        }
        self.metadata.title = title;
        self.metadata.title_source = Some(TitleSource::Agent);
        self.save_metadata(cx);
    }

    /// Asks the agent for a title once a chat's first turn ends, when the user
    /// turned smart titles on. A failure leaves the title from the first message.
    /// The menu can ask for one rename at a time, whatever the setting says.
    pub(crate) fn request_smart_title(&mut self, manual: bool, cx: &mut Context<Self>) {
        // Only a title the app made from the first message may be rewritten: a
        // name the user typed, a name an agent wrote, and a title saved before
        // titles had a source all stay.
        if self.metadata.title_source != Some(TitleSource::Auto) {
            return;
        }
        if !manual && !AgentChatSettings::get_global(cx).smart_titles {
            return;
        }
        let mut prompts = self.transcript.entries.iter().filter_map(|entry| match entry {
            Entry::User { text, .. } => Some(text),
            _ => None,
        });
        let Some(question) = prompts.next() else {
            return;
        };
        if !manual && prompts.next().is_some() {
            return;
        }
        let reply = self
            .transcript
            .entries
            .iter()
            .find_map(|entry| match entry {
                Entry::Assistant { markdown, .. } => Some(markdown.read(cx).source().to_string()),
                _ => None,
            })
            .unwrap_or_default();
        let prompt = smart_title_prompt(question, &reply);
        let kind = self.metadata.kind;
        let harness = self.harness.clone();
        let cwd = self.metadata.cwd.clone();
        let model = self.metadata.settings.model.clone();
        let deepseek_api_key = AgentChatSettings::get_global(cx).deepseek_api_key.clone();
        let work = spawn_agent_work(cx, async move {
            commit_message::run_once(kind, harness, model, prompt, cwd, deepseek_api_key).await
        });
        cx.spawn(async move |this, cx| {
            let timer = cx.background_executor().timer(SMART_TITLE_TIMEOUT);
            let reply = match futures::future::select(Box::pin(work), Box::pin(timer)).await {
                futures::future::Either::Left((Ok(Ok(reply)), _)) => Some(reply),
                futures::future::Either::Left((Ok(Err(error)), _)) => {
                    log::info!("smart title unavailable: {error}");
                    None
                }
                futures::future::Either::Left((Err(error), _)) => {
                    log::info!("smart title unavailable: {error}");
                    None
                }
                futures::future::Either::Right(_) => {
                    log::info!("smart title timed out");
                    None
                }
            };
            let Some(reply) = reply else {
                return;
            };
            this.update(cx, |this, cx| {
                let title = agent_title(&clean_title(&reply));
                if title.is_empty() || this.metadata.title_source != Some(TitleSource::Auto) {
                    return;
                }
                this.metadata.title = title;
                this.metadata.title_source = Some(TitleSource::Agent);
                this.save_metadata(cx);
            })
            .log_err();
        })
        .detach();
    }

    fn set_native_session_id(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.metadata.native_session_id.as_deref() != Some(session_id.as_str()) {
            self.metadata.native_session_id = Some(session_id);
            if self.native_fork_prompt.take().is_some() {
                self.metadata.fork_source = None;
                self.metadata.fork_context = None;
                for message in std::mem::take(&mut self.native_fork_errors) {
                    self.push_notice(message, true, cx);
                }
            }
            self.save_metadata(cx);
        }
    }

    fn touch(&mut self, cx: &mut Context<Self>) {
        self.metadata.updated_at = now();
        self.save_metadata(cx);
        self.save_entries(cx);
    }

    fn saved_transcript(&self, cx: &App) -> SavedTranscript {
        let mut subagents: Vec<SavedSubagent> = self
            .subagents
            .iter()
            .map(|(id, subagent)| SavedSubagent {
                id: id.clone(),
                entries: subagent.transcript.serialize(cx),
                status: subagent.status,
            })
            .collect();
        subagents.sort_by(|left, right| left.id.cmp(&right.id));
        let mut columns: Vec<SavedCompareColumn> = self
            .columns
            .iter()
            .map(|column| SavedCompareColumn {
                id: column.id.clone(),
                kind: column.kind,
                entries: column.transcript.serialize(cx),
                turn_usages: column.turn_usages.clone(),
                status: column.status,
            })
            .collect();
        columns.sort_by(|left, right| left.id.cmp(&right.id));
        SavedTranscript::Current {
            entries: self.transcript.serialize(cx),
            subagents,
            queue: self.queue.iter().map(|queued| (&queued.prompt).into()).collect(),
            columns,
        }
    }

    fn save_metadata(&mut self, cx: &mut Context<Self>) {
        if self.deleted {
            return;
        }
        cx.emit(SessionEvent::MetadataChanged);
        let metadata = self.metadata.clone();
        let directory = self.directory.clone();
        let previous_save = std::mem::replace(&mut self.save_metadata_task, Task::ready(()));
        self.save_metadata_task = cx.background_spawn(async move {
            previous_save.await;
            let path = metadata_path(&directory, &metadata.id);
            serde_json::to_vec_pretty(&metadata)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
    }

    fn save_entries(&mut self, cx: &mut Context<Self>) {
        if self.deleted {
            return;
        }
        let directory = self.directory.clone();
        self.save_entries_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let Some((id, entries)) = this
                .read_with(cx, |this, cx| {
                    (!this.deleted).then(|| (this.metadata.id.clone(), this.saved_transcript(cx)))
                })
                .log_err()
                .flatten()
            else {
                return;
            };
            cx.background_spawn(async move {
                serde_json::to_vec(&entries)
                    .map_err(anyhow::Error::from)
                    .and_then(|json| write_atomically(&entries_path(&directory, &id), &json))
                    .log_err();
            })
            .await;
        });
    }
}

#[derive(Clone)]
pub struct SessionSummary {
    pub id: String,
    pub kind: AgentKind,
    pub title: SharedString,
    pub created_at: i64,
    pub updated_at: i64,
    pub working: bool,
    pub needs_input: bool,
    pub pinned: bool,
    pub parent_id: Option<String>,
    pub side_chat: bool,
    pub outcome: Option<ChatOutcome>,
    pub unseen: bool,
    /// Who wrote the title; the list may only ask the agent for a new one when
    /// the app wrote it.
    pub title_source: Option<TitleSource>,
    pub archived_at: Option<i64>,
    pub auto_archived: bool,
    pub project_root: PathBuf,
    pub branch: Option<String>,
    pub native_session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatSort {
    #[default]
    Updated,
    Created,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatListPrefs {
    pub all_projects: bool,
    pub group_by_project: bool,
    pub sort: ChatSort,
    pub compact_rows: bool,
    pub collapsed_sections: Vec<String>,
    pub favorite_models: Vec<String>,
    pub dictation_device: Option<String>,
    /// 1.1.11 kept saved messages here; they now live in their own file.
    #[serde(rename = "saved_messages", skip_serializing)]
    pub(crate) legacy_saved_messages: Vec<SavedMessage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedMessage {
    pub chat_id: String,
    /// Where the message was in its chat; checked against `text` because chats can drop messages.
    pub entry: usize,
    pub text: String,
    pub from_agent: bool,
    pub saved_at: i64,
}

impl ChatListPrefs {
    pub fn favorite_key(kind: AgentKind, model_id: &str) -> String {
        format!("{}:{model_id}", kind.label())
    }

    pub fn is_favorite(&self, kind: AgentKind, model_id: &str) -> bool {
        self.favorite_models
            .contains(&Self::favorite_key(kind, model_id))
    }
}

pub enum StoreEvent {
    SessionFinished { id: String, errored: bool },
    SessionNeedsInput { id: String },
    /// The time rule archived these chats; the list offers to undo them.
    AutoArchived { ids: Vec<String> },
    AutoArchiveUndone,
}

fn chat_list_path(directory: &Path) -> PathBuf {
    directory.join("chat_list.json")
}

fn saved_messages_path(directory: &Path) -> PathBuf {
    directory.join("saved_messages.json")
}

fn fork_title(parent_title: &str, sessions: &[SessionMetadata]) -> String {
    if parent_title.is_empty() {
        return String::new();
    }
    let base = parent_title
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .filter(|(_, number)| number.parse::<u32>().is_ok_and(|number| number >= 2))
        .map_or(parent_title, |(base, _)| base);
    (2..)
        .map(|number| format!("{base} ({number})"))
        .find(|title| !sessions.iter().any(|session| session.title == *title))
        .unwrap_or_default()
}

fn fork_context(entries: &[SerializedEntry]) -> Option<String> {
    let history: Vec<serde_json::Value> = entries
        .iter()
        .filter_map(|entry| match entry {
            SerializedEntry::User { text, .. } => Some(("user", text.clone())),
            SerializedEntry::Assistant { text, .. } => Some(("assistant", text.clone())),
            SerializedEntry::Tool { call, output, .. } => Some((
                "assistant",
                format!(
                    "Tool: {}\n{}",
                    serde_json::to_string(call).unwrap_or_default(),
                    output.clone().unwrap_or_default()
                ),
            )),
            SerializedEntry::Thinking { .. }
            | SerializedEntry::Notice { .. }
            | SerializedEntry::Image { .. } => None,
        })
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(role, text)| serde_json::json!({ "role": role, "text": text }))
        .collect();
    (!history.is_empty()).then(|| serde_json::Value::Array(history).to_string())
}

pub(crate) struct ShellEnvLoaded(
    pub futures::future::Shared<futures::channel::oneshot::Receiver<()>>,
);

impl Global for ShellEnvLoaded {}

pub(crate) fn shell_env_loaded(cx: &App) -> impl std::future::Future<Output = ()> + Send + 'static {
    let loaded = cx.try_global::<ShellEnvLoaded>().map(|loaded| loaded.0.clone());
    async move {
        if let Some(loaded) = loaded {
            loaded.await.ok();
        }
    }
}

/// Agent CLIs and their config folders come from the login shell's environment, which loads after startup.
/// Collects the context servers declared by installed extensions, ready to be
/// resolved into launch commands for the harness.
fn extension_mcp_candidates(cx: &App) -> Vec<(Arc<str>, Arc<dyn extension::Extension>)> {
    fn collect(
        candidates: &mut Vec<(Arc<str>, Arc<dyn extension::Extension>)>,
        store: &extension_host::ExtensionStore,
        extension_id: &Arc<str>,
        manifest: &extension::ExtensionManifest,
    ) {
        for server_id in manifest.context_servers.keys() {
            // The first extension to declare a server name wins; dev extensions
            // are collected before installed ones so local development
            // overrides marketplace extensions.
            if candidates.iter().any(|(id, _)| id == server_id) {
                continue;
            }
            if let Some(extension) = store.wasm_extension_for_id(extension_id) {
                candidates.push((server_id.clone(), extension));
            }
        }
    }

    let Some(store) = extension_host::ExtensionStore::try_global(cx) else {
        return Vec::new();
    };
    let store = store.read(cx);
    let mut candidates = Vec::new();
    for manifest in store.dev_extensions() {
        collect(&mut candidates, &store, &manifest.id, manifest);
    }
    for (extension_id, entry) in store.installed_extensions() {
        collect(&mut candidates, &store, extension_id, &entry.manifest);
    }
    candidates
}

/// Resolves the launch command for each collected context server. Servers
/// whose extension fails to produce a command are skipped so a broken
/// extension cannot block the chat.
async fn resolve_extension_mcp_servers(
    candidates: Vec<(Arc<str>, Arc<dyn extension::Extension>)>,
) -> Vec<McpServerStdio> {
    /// Chats are cwd-based and hold no project handle, so extensions see no
    /// worktree ids and fall back to their global defaults.
    struct SessionProjectDelegate;

    impl extension::ProjectDelegate for SessionProjectDelegate {
        fn worktree_ids(&self) -> Vec<u64> {
            Vec::new()
        }
    }

    let project: Arc<dyn extension::ProjectDelegate> = Arc::new(SessionProjectDelegate);
    let mut servers = Vec::new();
    for (server_id, extension) in candidates {
        match extension
            .context_server_command(server_id.clone(), project.clone())
            .await
        {
            Ok(command) => servers.push(McpServerStdio {
                name: server_id.to_string(),
                command: command.command.to_string_lossy().into_owned(),
                args: command.args,
                env: command
                    .env
                    .into_iter()
                    .map(|(name, value)| McpEnvVariable { name, value })
                    .collect(),
            }),
            Err(error) => {
                log::warn!("skipping extension context server {server_id}: {error:#}");
            }
        }
    }
    servers
}

fn spawn_agent_work<T: 'static, F, R>(
    cx: &Context<T>,
    work: F,
) -> Task<std::result::Result<R, gpui_tokio::JoinError>>
where
    F: std::future::Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    let env_loaded = shell_env_loaded(cx);
    gpui_tokio::Tokio::spawn(cx, async move {
        env_loaded.await;
        work.await
    })
}

fn shell_env_is_loaded(cx: &App) -> bool {
    cx.try_global::<ShellEnvLoaded>()
        .is_none_or(|loaded| loaded.0.peek().is_some())
}

struct GlobalAgentStore(Entity<AgentStore>);

impl Global for GlobalAgentStore {}

impl EventEmitter<StoreEvent> for AgentStore {}

const MAX_METADATA_BYTES_PER_SESSION: u64 = 256 * 1024;
const MAX_TOTAL_METADATA_BYTES: u64 = 64 * 1024 * 1024;

/// Sessions eligible for metadata cleanup: archived long enough ago, never
/// pinned, and not a fork source. Active chats and their data are never
/// touched. Sorted oldest first so the caller can delete until under budget.
fn metadata_cleanup_candidates(
    sessions: &[(SessionMetadata, u64)],
    now_seconds: i64,
    retention_days: u32,
    clean_after_bytes: u64,
) -> Vec<String> {
    let cutoff = now_seconds - i64::from(retention_days.max(1)) * 86_400;
    let total: u64 = sessions.iter().map(|(_, bytes)| *bytes).sum();
    if total <= clean_after_bytes {
        return Vec::new();
    }
    let fork_sources: HashSet<&str> = sessions
        .iter()
        .filter_map(|(metadata, _)| metadata.fork_source.as_deref())
        .collect();
    let mut candidates: Vec<(i64, String)> = sessions
        .iter()
        .filter(|(metadata, bytes)| {
            metadata.archived_at.is_some_and(|archived| archived <= cutoff)
                && !metadata.pinned
                && *bytes <= MAX_METADATA_BYTES_PER_SESSION
                && !fork_sources.contains(metadata.id.as_str())
        })
        .map(|(metadata, _)| (metadata.updated_at, metadata.id.clone()))
        .collect();
    candidates.sort_by_key(|(updated, _)| *updated);
    candidates.into_iter().map(|(_, id)| id).collect()
}

/// The chats the time rule archives: nothing written in for `days`, not pinned,
/// named, or in use, and only while the list is long enough to need tidying.
///
/// This reads metadata alone, so a sweep never opens a chat's transcript.
fn auto_archive_candidates(
    sessions: &[SessionMetadata],
    now: i64,
    days: u32,
    busy: &HashSet<String>,
) -> Vec<String> {
    let cutoff = now - i64::from(days) * 86_400;
    let mut old: Vec<&SessionMetadata> = sessions
        .iter()
        .filter(|metadata| {
            metadata.archived_at.is_none()
                && !metadata.pinned
                && !metadata.title.is_empty()
                && !busy.contains(&metadata.id)
                && metadata.updated_at <= cutoff
        })
        .collect();
    let visible = sessions
        .iter()
        .filter(|metadata| metadata.archived_at.is_none())
        .count();
    if visible < AUTO_ARCHIVE_MIN_TOTAL {
        return Vec::new();
    }
    old.sort_by_key(|metadata| metadata.updated_at);
    old.into_iter()
        .take(AUTO_ARCHIVE_MAX_BATCH)
        .map(|metadata| metadata.id.clone())
        .collect()
}

/// Owns every live chat, so an agent keeps running after its tab is closed.
pub struct AgentStore {
    directory: Arc<Path>,
    sessions: Vec<SessionMetadata>,
    live: HashMap<String, Entity<AgentSession>>,
    languages: Arc<LanguageRegistry>,
    harnesses: HashMap<AgentKind, Arc<dyn Harness>>,
    catalogs: HashMap<AgentKind, ModelCatalog>,
    unlisted_models: HashMap<AgentKind, Vec<String>>,
    defaults: HashMap<AgentKind, RunSettings>,
    plan_usage: HashMap<AgentKind, PlanUsageState>,
    commands: HashMap<(AgentKind, PathBuf), CommandCatalog>,
    skills: HashMap<(AgentKind, PathBuf), SkillCatalog>,
    accounts: HashMap<AgentKind, AccountsState>,
    list_prefs: ChatListPrefs,
    save_list_prefs_task: Task<()>,
    saved_messages: Vec<SavedMessage>,
    save_saved_messages_task: Task<()>,
    metadata_writes: HashMap<String, Task<()>>,
    save_defaults_task: Task<()>,
    load_task: Option<Shared<Task<()>>>,
    agent_updates: HashMap<AgentKind, AgentUpdate>,
    idle_sleep_guard: Option<Task<()>>,
    /// The chats the time rule archived since the app started, so the list can
    /// offer to undo them.
    last_auto_archive: Vec<String>,
    auto_archive_task: Option<Task<()>>,
}

#[derive(Clone)]
pub enum AgentUpdateStatus {
    Updating,
    Finished(SharedString),
    Failed {
        message: SharedString,
        reason: SharedString,
    },
}

struct AgentUpdate {
    status: Option<AgentUpdateStatus>,
    checked_at: Instant,
    _task: Task<()>,
}

#[derive(Default)]
struct ModelCatalog {
    models: Vec<Model>,
    fallback: Vec<Model>,
    loaded: bool,
    /// When `models` was last read from a config file the user can edit, so a
    /// picker opened later can pick up edits without a restart.
    refreshed_at: Option<Instant>,
    _task: Option<Task<()>>,
}

#[derive(Default)]
pub struct AccountsState {
    pub accounts: Vec<agent_harness::accounts::Account>,
    pub usage: HashMap<String, std::result::Result<PlanUsage, String>>,
    pub error: Option<SharedString>,
    pub loading: bool,
    pub switching: Option<String>,
    _listing: Option<Task<()>>,
    _activation: Option<Task<()>>,
}

fn accounts_dir() -> PathBuf {
    paths::data_dir().clone()
}

#[derive(Default)]
pub struct SkillCatalog {
    pub skills: Vec<agent_harness::Skill>,
    pub loaded: bool,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

#[derive(Default)]
pub struct CommandCatalog {
    pub commands: Vec<SlashCommand>,
    pub loaded: bool,
    pub error: Option<SharedString>,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

impl CommandCatalog {
    pub fn is_loading(&self) -> bool {
        self._task.is_some()
    }
}

#[derive(Default)]
pub struct PlanUsageState {
    pub usage: Option<PlanUsage>,
    pub error: Option<SharedString>,
    pub loading: bool,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

fn defaults_path(directory: &Path) -> PathBuf {
    directory.join("defaults.json")
}

const AGENT_UPDATE_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const AGENT_UPDATE_STATUS_SHOWN_FOR: Duration = Duration::from_secs(10);

fn agent_updates_path(directory: &Path) -> PathBuf {
    directory.join("agent_updates.json")
}

/// Recorded before updating, so an update that never finishes isn't retried on every new chat.
fn claim_update_attempt(path: &Path, kind: AgentKind) -> bool {
    static ATTEMPTS_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _locked = ATTEMPTS_FILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut attempts: HashMap<AgentKind, u64> = std::fs::read(path)
        .ok()
        .and_then(|json| serde_json::from_slice(&json).log_err())
        .unwrap_or_default();
    if attempts
        .get(&kind)
        .is_some_and(|last| now.saturating_sub(*last) < AGENT_UPDATE_INTERVAL.as_secs())
    {
        return false;
    }
    attempts.insert(kind, now);
    let saved = serde_json::to_vec(&attempts)
        .map_err(anyhow::Error::from)
        .and_then(|json| {
            if let Some(directory) = path.parent() {
                std::fs::create_dir_all(directory)?;
            }
            Ok(std::fs::write(path, json)?)
        });
    if let Err(error) = saved {
        log::warn!("couldn't record the agent update attempt: {error}");
    }
    true
}

/// The effort to switch to when the model doesn't offer the chat's, so what's sent matches the picker.
pub(crate) fn reasoning_for_model(
    settings: &RunSettings,
    models: &[Model],
) -> Option<Option<ReasoningLevel>> {
    let level = settings.reasoning?;
    let model = agent_harness::view::selected_catalog_model(models, settings.model.as_deref())?;
    if model.reasoning_levels.contains(&level) {
        return None;
    }
    Some(agent_harness::view::clamp_reasoning(
        Some(level),
        &model.reasoning_levels,
    ))
}

pub(crate) fn working_agent_count(cx: &App) -> usize {
    cx.try_global::<GlobalAgentStore>()
        .map_or(0, |store| store.0.read(cx).working_count(cx))
}

pub(crate) fn load_saved_chats(cx: &mut App) {
    if let Some(store) = cx
        .try_global::<GlobalAgentStore>()
        .map(|store| store.0.clone())
    {
        store.update(cx, |store, cx| store.load_saved_chats(cx));
    }
}

pub(crate) fn stop_all_agents(cx: &mut App) {
    let Some(store) = cx
        .try_global::<GlobalAgentStore>()
        .map(|store| store.0.clone())
    else {
        return;
    };
    let sessions: Vec<Entity<AgentSession>> = store.read(cx).live.values().cloned().collect();
    for session in sessions {
        session.update(cx, |session, cx| {
            if session.is_working() {
                session.stop(cx);
            }
        });
    }
}

fn announce_activity_changes(store: &Entity<AgentStore>, cx: &mut App) {
    let Some(changes) = workspace::agent_activity_changes(cx) else {
        return;
    };
    let mut last_seen = Vec::new();
    cx.observe(store, move |store, cx| {
        let activities = store.read(cx).agent_activities(cx);
        if activities != last_seen {
            last_seen = activities;
            changes.update(cx, |_, cx| cx.notify());
        }
    })
    .detach();
}

pub(crate) fn project_agent_activity(
    roots: &[PathBuf],
    cx: &App,
) -> Option<workspace::AgentActivity> {
    cx.try_global::<GlobalAgentStore>()?
        .0
        .read(cx)
        .agent_activity_in(roots, cx)
}

pub(crate) fn quit_warning(cx: &App) -> Option<String> {
    let settings = AgentChatSettings::get_global(cx);
    if !settings.enabled || !settings.confirm_quit_while_working {
        return None;
    }
    match working_agent_count(cx) {
        0 => None,
        1 => Some(t!("An agent is still working.").to_string()),
        count => Some(t!("{count} agents are still working.", count = count).to_string()),
    }
}

impl AgentStore {
    fn agent_activity_in(&self, roots: &[PathBuf], cx: &App) -> Option<workspace::AgentActivity> {
        self.live
            .values()
            .map(|session| session.read(cx))
            .filter(|session| session.metadata.is_in(roots))
            .filter_map(|session| session.agent_activity())
            .max_by_key(|activity| *activity == workspace::AgentActivity::NeedsInput)
    }

    fn agent_activities(&self, cx: &App) -> Vec<(String, workspace::AgentActivity)> {
        let mut activities: Vec<_> = self
            .live
            .iter()
            .filter_map(|(id, session)| Some((id.clone(), session.read(cx).agent_activity()?)))
            .collect();
        activities.sort_by(|a, b| a.0.cmp(&b.0));
        activities
    }

    fn working_count(&self, cx: &App) -> usize {
        self.live
            .values()
            .filter(|session| {
                let session = session.read(cx);
                session.is_working() && !session.is_deleted()
            })
            .count()
    }

    pub fn global(languages: Arc<LanguageRegistry>, cx: &mut App) -> Entity<Self> {
        if let Some(store) = cx.try_global::<GlobalAgentStore>() {
            return store.0.clone();
        }
        let directory = paths::data_dir().join("agent_sessions");
        let store = cx.new(|cx| Self::new(directory.into(), languages, cx));
        cx.set_global(GlobalAgentStore(store.clone()));
        crate::notifications::watch(&store, cx);
        announce_activity_changes(&store, cx);
        store
    }

    fn new(directory: Arc<Path>, languages: Arc<LanguageRegistry>, cx: &mut Context<Self>) -> Self {
        let mut store = Self {
            directory,
            sessions: Vec::new(),
            live: HashMap::default(),
            languages,
            harnesses: HashMap::default(),
            catalogs: HashMap::default(),
            unlisted_models: HashMap::default(),
            defaults: HashMap::default(),
            plan_usage: HashMap::default(),
            commands: HashMap::default(),
            skills: HashMap::default(),
            accounts: HashMap::default(),
            list_prefs: ChatListPrefs::default(),
            save_list_prefs_task: Task::ready(()),
            saved_messages: Vec::new(),
            save_saved_messages_task: Task::ready(()),
            metadata_writes: HashMap::default(),
            save_defaults_task: Task::ready(()),
            load_task: None,
            agent_updates: HashMap::default(),
            idle_sleep_guard: None,
            last_auto_archive: Vec::new(),
            auto_archive_task: None,
        };
        cx.observe_self(|store, cx| store.update_idle_sleep_guard(cx)).detach();
        cx.observe_global::<settings::SettingsStore>(|store, cx| {
            store.update_idle_sleep_guard(cx);
            // Turning the rule on, or shortening its window, should take effect now.
            store.auto_archive_sweep(cx);
        })
        .detach();
        if AgentChatSettings::get_global(cx).enabled {
            store.load_saved_chats(cx);
        }
        store.watch_auto_archive(cx);
        store
    }

    /// Runs the time rule every few hours, so chats age out whether or not the
    /// panel is open. The first run happens when the saved chats finish loading.
    fn watch_auto_archive(&mut self, cx: &mut Context<Self>) {
        self.auto_archive_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTO_ARCHIVE_INTERVAL).await;
                this.update(cx, |this, cx| this.auto_archive_sweep(cx))
                    .log_err();
            }
        }));
    }

    fn has_agent_working_unattended(&self, cx: &App) -> bool {
        self.live.values().any(|session| {
            session.read(cx).agent_activity() == Some(workspace::AgentActivity::Working)
        })
    }

    fn update_idle_sleep_guard(&mut self, cx: &mut Context<Self>) {
        let keep_awake = AgentChatSettings::get_global(cx).prevent_idle_sleep
            && self.has_agent_working_unattended(cx);
        if keep_awake == self.idle_sleep_guard.is_some() {
            return;
        }
        self.idle_sleep_guard = keep_awake.then(|| {
            let guard = cx.prevent_idle_sleep(&t!("An agent is working"));
            cx.spawn(async move |_, _| match guard.await {
                Ok(_guard) => futures::future::pending::<()>().await,
                Err(error) => log::warn!("Failed to keep the computer awake: {error:#}"),
            })
        });
    }

    fn load_saved_chats(&mut self, cx: &mut Context<Self>) {
        if self.load_task.is_some() {
            return;
        }
        let load = cx.spawn({
            let directory = self.directory.clone();
            async move |this, cx| {
                let defaults_file = defaults_path(&directory);
                let list_file = chat_list_path(&directory);
                let saved_file = saved_messages_path(&directory);
                let (sessions, defaults, list_prefs, saved_messages) = cx
                    .background_spawn(async move {
                        let defaults = std::fs::read(&defaults_file).ok().and_then(|json| {
                            serde_json::from_slice::<HashMap<AgentKind, RunSettings>>(&json)
                                .log_err()
                        });
                        let list_prefs = std::fs::read(&list_file).ok().and_then(|json| {
                            serde_json::from_slice::<ChatListPrefs>(&json).log_err()
                        });
                        let saved_messages = std::fs::read(&saved_file).ok().and_then(|json| {
                            serde_json::from_slice::<Vec<SavedMessage>>(&json).log_err()
                        });
                        (
                            load_all_metadata(&directory),
                            defaults,
                            list_prefs,
                            saved_messages,
                        )
                    })
                    .await;
                let sessions = sessions.log_err().unwrap_or_default();
                this.update(cx, |this, cx| {
                    if let Some(defaults) = defaults {
                        this.defaults = defaults;
                    }
                    if let Some(mut list_prefs) = list_prefs {
                        let legacy = std::mem::take(&mut list_prefs.legacy_saved_messages);
                        this.list_prefs = list_prefs;
                        if saved_messages.is_none() && !legacy.is_empty() {
                            this.update_saved_messages(|saved| *saved = legacy, cx);
                            this.update_list_prefs(|_| {}, cx);
                        }
                    }
                    if let Some(saved_messages) = saved_messages {
                        this.saved_messages = saved_messages;
                    }
                    for metadata in sessions {
                        if !this.sessions.iter().any(|known| known.id == metadata.id) {
                            this.sessions.push(metadata);
                        }
                    }
                    this.sort();
                    this.auto_archive_sweep(cx);
                    cx.notify();
                })
                .log_err();
            }
        });
        self.load_task = Some(load.shared());
    }

    /// Waits for the saved chat list, which may still be loading at startup.
    pub fn open_saved_session(
        &mut self,
        id: SharedString,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let loaded = self.load_task.clone();
        cx.spawn(async move |this, cx| {
            if let Some(loaded) = loaded {
                loaded.await;
            }
            this.update(cx, |this, cx| this.open_session(&id, cx))?
                .await
        })
    }

    pub(crate) fn harness(&mut self, kind: AgentKind) -> Arc<dyn Harness> {
        self.harnesses
            .entry(kind)
            .or_insert_with(|| kind.new_harness())
            .clone()
    }

    pub fn languages(&self) -> &Arc<LanguageRegistry> {
        &self.languages
    }

    pub fn models(&self, kind: AgentKind) -> &[Model] {
        match self.catalogs.get(&kind) {
            Some(catalog) if !catalog.models.is_empty() => &catalog.models,
            Some(catalog) => &catalog.fallback,
            None => &[],
        }
    }

    /// The catalog plus models chats used that it doesn't list, so a switch away can be undone.
    pub fn picker_models(&self, kind: AgentKind, selected: Option<&str>) -> Vec<Model> {
        let mut models = self.models(kind).to_vec();
        let remembered = self.unlisted_models.get(&kind).into_iter().flatten();
        for id in selected.into_iter().chain(remembered.map(String::as_str)) {
            if agent_harness::view::selected_catalog_model(&models, Some(id)).is_none() {
                models.push(Model {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    description: None,
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                });
            }
        }
        models
    }

    pub fn remember_unlisted_model(&mut self, kind: AgentKind, id: &str) {
        if agent_harness::view::selected_catalog_model(self.models(kind), Some(id)).is_some() {
            return;
        }
        let remembered = self.unlisted_models.entry(kind).or_default();
        if !remembered.iter().any(|remembered| remembered == id) {
            remembered.push(id.to_owned());
        }
    }

    pub(crate) fn discovered_models(&self, kind: AgentKind) -> Option<&[Model]> {
        self.catalogs
            .get(&kind)
            .filter(|catalog| catalog.loaded)
            .map(|catalog| catalog.models.as_slice())
    }

    /// `cwd` is the folder of the session asking for the catalogue, when there is
    /// one. A project checkout supplies the bundled runtime that an executable
    /// copied out of its release cannot find on its own.
    pub fn ensure_models(
        &mut self,
        kind: AgentKind,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let harness = self.harness(kind);
        let env_loaded = shell_env_is_loaded(cx);
        let catalog = self.catalogs.entry(kind).or_default();
        if catalog.fallback.is_empty() && env_loaded {
            catalog.fallback = harness.fallback_models();
        }
        if catalog.loaded || catalog._task.is_some() {
            return;
        }
        self.discover_models(kind, cwd, harness, cx);
    }

    /// Re-read a catalogue that comes from a config file the user edits while Wu
    /// runs (Pi's `models.json`, which cc-switch rewrites). Without this the
    /// picker would keep showing whatever was there at launch.
    pub fn refresh_models_if_editable(
        &mut self,
        kind: AgentKind,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let harness = self.harness(kind);
        if !harness.models_follow_config_file() {
            return;
        }
        let stale = self.catalogs.get(&kind).is_none_or(|catalog| {
            catalog._task.is_none()
                && catalog
                    .refreshed_at
                    .is_none_or(|refreshed_at| refreshed_at.elapsed() >= CONFIG_CATALOG_REFRESH)
        });
        if stale {
            self.discover_models(kind, cwd, harness, cx);
        }
    }

    fn discover_models(
        &mut self,
        kind: AgentKind,
        cwd: Option<PathBuf>,
        harness: Arc<dyn Harness>,
        cx: &mut Context<Self>,
    ) {
        let discovery = spawn_agent_work(cx, async move {
            match &cwd {
                Some(cwd) => harness.models_in(cwd).await,
                None => harness.models().await,
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let models = match discovery.await {
                Ok(Ok(models)) => {
                    log::info!(
                        "{} model discovery found {} models, starting with {:?}",
                        kind.label(),
                        models.len(),
                        models.first().map(|model| &model.id)
                    );
                    models
                }
                Ok(Err(error)) => {
                    log::info!("{} model discovery failed: {error}", kind.label());
                    Vec::new()
                }
                Err(error) => {
                    log::error!("{} model discovery stopped: {error}", kind.label());
                    Vec::new()
                }
            };
            this.update(cx, |this, cx| {
                let fallback = this.harness(kind).fallback_models();
                let catalog = this.catalogs.entry(kind).or_default();
                catalog.fallback = fallback;
                catalog.loaded = !models.is_empty();
                catalog.models = models;
                catalog.refreshed_at = Some(Instant::now());
                catalog._task = None;
                cx.notify();
            })
            .log_err();
        });
        if let Some(catalog) = self.catalogs.get_mut(&kind) {
            catalog._task = Some(task);
        }
    }

    pub fn skills(&self, kind: AgentKind, cwd: &Path) -> Option<&SkillCatalog> {
        self.skills.get(&(kind, cwd.to_path_buf()))
    }

    pub fn refresh_skills(&mut self, kind: AgentKind, cwd: PathBuf, cx: &mut Context<Self>) {
        let key = (kind, cwd.clone());
        if self.skills.get(&key).is_some_and(|catalog| {
            catalog._task.is_some()
                || catalog
                    .fetched_at
                    .is_some_and(|fetched_at| fetched_at.elapsed() < CATALOG_REFRESH_INTERVAL)
        }) {
            return;
        }
        let harness = self.harness(kind);
        let discovery = spawn_agent_work(cx, async move { harness.skills(&cwd).await });
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let skills = match discovery.await {
                    Ok(Ok(skills)) => skills,
                    Ok(Err(error)) => {
                        log::info!("{} skill discovery failed: {error}", kind.label());
                        Vec::new()
                    }
                    Err(error) => {
                        log::error!("{} skill discovery stopped: {error}", kind.label());
                        Vec::new()
                    }
                };
                this.update(cx, |this, cx| {
                    let catalog = this.skills.entry(key).or_default();
                    catalog._task = None;
                    catalog.loaded = true;
                    catalog.fetched_at = Some(Instant::now());
                    catalog.skills = skills;
                    cx.notify();
                })
                .log_err();
            }
        });
        self.skills.entry(key).or_default()._task = Some(task);
    }

    pub fn commands(&self, kind: AgentKind, cwd: &Path) -> Option<&CommandCatalog> {
        self.commands.get(&(kind, cwd.to_path_buf()))
    }

    pub fn refresh_commands(&mut self, kind: AgentKind, cwd: PathBuf, cx: &mut Context<Self>) {
        let key = (kind, cwd.clone());
        if self.commands.get(&key).is_some_and(|catalog| {
            catalog.is_loading()
                || catalog
                    .fetched_at
                    .is_some_and(|fetched_at| fetched_at.elapsed() < CATALOG_REFRESH_INTERVAL)
        }) {
            return;
        }
        let harness = self.harness(kind);
        let discovery = spawn_agent_work(cx, async move { harness.commands(&cwd).await });
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let result = match discovery.await {
                    Ok(result) => result.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                this.update(cx, |this, cx| {
                    let catalog = this.commands.entry(key).or_default();
                    catalog._task = None;
                    catalog.loaded = true;
                    catalog.fetched_at = Some(Instant::now());
                    match result {
                        Ok(commands) => {
                            catalog.commands = commands;
                            catalog.error = None;
                        }
                        Err(error) => {
                            log::info!("{} command discovery failed: {error}", kind.label());
                            catalog.error = Some(error.into());
                        }
                    }
                    cx.notify();
                })
                .log_err();
            }
        });
        self.commands.entry(key).or_default()._task = Some(task);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn skip_plan_usage(&mut self) {
        for kind in AgentKind::ALL {
            self.plan_usage.entry(kind).or_default().loading = true;
        }
    }

    pub fn accounts(&self, kind: AgentKind) -> Option<&AccountsState> {
        self.accounts.get(&kind)
    }

    pub fn refresh_accounts(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if !kind.has_plan_usage() {
            return;
        }
        let state = self.accounts.entry(kind).or_default();
        if state.loading {
            return;
        }
        state.loading = true;
        let harness_id = kind.harness_id();
        let listing = spawn_agent_work(cx, async move {
            agent_harness::accounts::list(harness_id, &accounts_dir()).await
        });
        let http = cx.http_client();
        let task = cx.spawn(async move |this, cx| {
            let accounts = match listing.await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            let others: Vec<String> = accounts
                .as_ref()
                .map(|accounts| {
                    accounts
                        .iter()
                        .filter(|account| !account.active)
                        .map(|account| account.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                let state = this.accounts.entry(kind).or_default();
                state.loading = false;
                match accounts {
                    Ok(accounts) => {
                        state.accounts = accounts;
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error.into()),
                }
                cx.notify();
            })
            .log_err();
            for account_id in others {
                let request = {
                    let account_id = account_id.clone();
                    let Ok(request) = this.update(cx, |_, cx| {
                        spawn_agent_work(cx, async move {
                            agent_harness::accounts::usage_request(
                                harness_id,
                                &account_id,
                                &accounts_dir(),
                            )
                            .await
                        })
                    }) else {
                        return;
                    };
                    request
                };
                let usage = fetch_plan_usage(harness_id, request, http.clone()).await;
                this.update(cx, |this, cx| {
                    this.accounts
                        .entry(kind)
                        .or_default()
                        .usage
                        .insert(account_id, usage);
                    cx.notify();
                })
                .log_err();
            }
        });
        if let Some(state) = self.accounts.get_mut(&kind) {
            state._listing = Some(task);
        }
        cx.notify();
    }

    pub fn activate_account(&mut self, kind: AgentKind, account_id: String, cx: &mut Context<Self>) {
        let state = self.accounts.entry(kind).or_default();
        if state.switching.is_some() {
            return;
        }
        state.switching = Some(account_id.clone());
        let harness_id = kind.harness_id();
        let activation = spawn_agent_work(cx, async move {
            agent_harness::accounts::activate(harness_id, &account_id, &accounts_dir()).await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = match activation.await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            this.update(cx, |this, cx| {
                let state = this.accounts.entry(kind).or_default();
                state.switching = None;
                if let Err(error) = result {
                    state.error = Some(error.into());
                }
                if let Some(usage) = this.plan_usage.get_mut(&kind) {
                    usage.fetched_at = None;
                }
                if let Some(catalog) = this.catalogs.get_mut(&kind) {
                    catalog.loaded = false;
                }
                this.refresh_plan_usage(kind, true, cx);
                this.ensure_models(kind, None, cx);
                this.refresh_accounts(kind, cx);
            })
            .log_err();
        });
        if let Some(state) = self.accounts.get_mut(&kind) {
            state._activation = Some(task);
        }
        cx.notify();
    }

    pub fn agent_update(&self, kind: AgentKind) -> Option<&AgentUpdateStatus> {
        self.agent_updates.get(&kind)?.status.as_ref()
    }

    pub fn update_agent_if_due(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if self
            .agent_updates
            .get(&kind)
            .is_some_and(|update| update.checked_at.elapsed() < AGENT_UPDATE_INTERVAL)
        {
            return;
        }
        let harness = self.harness(kind);
        let attempts = agent_updates_path(&self.directory);
        let claim = spawn_agent_work(cx, {
            let harness = harness.clone();
            async move {
                let args = harness.update_args();
                let executable = harness.executable_path().filter(|_| !args.is_empty())?;
                claim_update_attempt(&attempts, kind).then_some((executable, args))
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let Ok(Some((executable, args))) = claim.await else {
                return;
            };
            let Some(run) = this
                .update(cx, |this, cx| {
                    this.set_agent_update(kind, Some(AgentUpdateStatus::Updating), cx);
                    spawn_agent_work(
                        cx,
                        agent_harness::update::update_cli(executable, args, move || {
                            harness.executable_path()
                        }),
                    )
                })
                .log_err()
            else {
                return;
            };
            let label = kind.label();
            let failed = |reason: String| AgentUpdateStatus::Failed {
                message: t!("Couldn't update {agent}", agent = label),
                reason: reason.into(),
            };
            let status = match run.await {
                Ok(Ok(agent_harness::update::UpdateOutcome::Updated(Some(version)))) => {
                    AgentUpdateStatus::Finished(t!(
                        "{agent} updated to {version}",
                        agent = label,
                        version = version
                    ))
                }
                Ok(Ok(agent_harness::update::UpdateOutcome::Updated(None))) => {
                    AgentUpdateStatus::Finished(t!("{agent} updated", agent = label))
                }
                Ok(Ok(agent_harness::update::UpdateOutcome::UpToDate)) => {
                    AgentUpdateStatus::Finished(t!("{agent} is up to date", agent = label))
                }
                Ok(Err(error)) => failed(error.0),
                Err(error) => failed(error.to_string()),
            };
            this.update(cx, |this, cx| this.set_agent_update(kind, Some(status), cx))
                .log_err();
            cx.background_executor()
                .timer(AGENT_UPDATE_STATUS_SHOWN_FOR)
                .await;
            this.update(cx, |this, cx| this.set_agent_update(kind, None, cx))
                .log_err();
        });
        self.agent_updates.insert(
            kind,
            AgentUpdate {
                status: None,
                checked_at: Instant::now(),
                _task: task,
            },
        );
    }

    fn set_agent_update(
        &mut self,
        kind: AgentKind,
        status: Option<AgentUpdateStatus>,
        cx: &mut Context<Self>,
    ) {
        if let Some(update) = self.agent_updates.get_mut(&kind) {
            update.status = status;
            cx.notify();
        }
    }

    pub fn plan_usage(&self, kind: AgentKind) -> Option<&PlanUsageState> {
        self.plan_usage.get(&kind)
    }

    pub fn refresh_plan_usage(&mut self, kind: AgentKind, force: bool, cx: &mut Context<Self>) {
        if !kind.has_plan_usage() {
            return;
        }
        let state = self.plan_usage.entry(kind).or_default();
        let min_age = if force {
            USAGE_FORCED_MIN_INTERVAL
        } else {
            USAGE_REFRESH_INTERVAL
        };
        if state.loading
            || state
                .fetched_at
                .is_some_and(|fetched_at| fetched_at.elapsed() < min_age)
        {
            return;
        }
        state.loading = true;
        let harness_id = kind.harness_id();
        let request = spawn_agent_work(cx, async move {
            agent_harness::usage::usage_request(harness_id).await
        });
        let http = cx.http_client();
        let task = cx.spawn(async move |this, cx| {
            let result = fetch_plan_usage(harness_id, request, http).await;
            this.update(cx, |this, cx| {
                let state = this.plan_usage.entry(kind).or_default();
                state.loading = false;
                state.fetched_at = Some(Instant::now());
                state._task = None;
                match result {
                    Ok(usage) => {
                        state.usage = Some(usage);
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error.into()),
                }
                cx.notify();
            })
            .log_err();
        });
        if let Some(state) = self.plan_usage.get_mut(&kind) {
            state._task = Some(task);
        }
    }

    fn new_chat_settings(&self, kind: AgentKind, cx: &App) -> RunSettings {
        let mut settings = self.defaults.get(&kind).cloned().unwrap_or_default();
        let chat_settings = AgentChatSettings::get_global(cx);
        if let Some(effort) = chat_settings.default_effort {
            settings.reasoning = Some(effort);
            if let Some(reasoning) = self
                .models_discovered(kind)
                .and_then(|models| reasoning_for_model(&settings, models))
            {
                settings.reasoning = reasoning;
            }
        }
        settings.permission = chat_settings.default_permission(kind);
        settings
    }

    fn remember_settings(
        &mut self,
        kind: AgentKind,
        settings: RunSettings,
        cx: &mut Context<Self>,
    ) {
        if self.defaults.get(&kind) == Some(&settings) {
            return;
        }
        self.defaults.insert(kind, settings);
        let defaults = self.defaults.clone();
        let path = defaults_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_defaults_task, Task::ready(()));
        self.save_defaults_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&defaults)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
    }

    pub fn sessions_in(&self, roots: &[PathBuf], cx: &App) -> Vec<SessionSummary> {
        let all_projects = self.list_prefs.all_projects;
        let mut summaries: Vec<SessionSummary> = self
            .sessions
            .iter()
            .filter(|metadata| all_projects || metadata.is_in(roots))
            .map(|metadata| {
                let live = self.live.get(&metadata.id).map(|session| session.read(cx));
                SessionSummary {
                    id: metadata.id.clone(),
                    kind: metadata.kind,
                    title: display_title(&metadata.title),
                    created_at: metadata.created_at,
                    updated_at: metadata.updated_at,
                    working: live.is_some_and(|session| session.is_working()),
                    needs_input: live.is_some_and(|session| !session.pending_questions.is_empty()),
                    pinned: metadata.pinned,
                    parent_id: metadata.parent_id.clone(),
                    side_chat: metadata.side_chat,
                    outcome: metadata.outcome,
                    unseen: metadata.unseen,
                    title_source: metadata.title_source,
                    archived_at: metadata.archived_at,
                    auto_archived: metadata.auto_archived,
                    project_root: metadata.project_root().to_path_buf(),
                    branch: metadata.branch.clone(),
                    native_session_id: metadata.native_session_id.clone(),
                }
            })
            .collect();
        if self.list_prefs.sort == ChatSort::Created {
            summaries.sort_by_key(|summary| std::cmp::Reverse(summary.created_at));
        }
        summaries
    }

    pub fn sessions_metadata(&self) -> impl Iterator<Item = &SessionMetadata> {
        self.sessions.iter()
    }

    pub fn list_prefs(&self) -> &ChatListPrefs {
        &self.list_prefs
    }

    pub fn update_list_prefs(&mut self, change: impl FnOnce(&mut ChatListPrefs), cx: &mut Context<Self>) {
        change(&mut self.list_prefs);
        let prefs = self.list_prefs.clone();
        let path = chat_list_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_list_prefs_task, Task::ready(()));
        self.save_list_prefs_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&prefs)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        cx.notify();
    }

    pub fn saved_messages(&self) -> &[SavedMessage] {
        &self.saved_messages
    }

    pub fn saved_text(&self, chat_id: &str, entry: usize) -> Option<&str> {
        self.saved_messages
            .iter()
            .find(|saved| saved.chat_id == chat_id && saved.entry == entry)
            .map(|saved| saved.text.as_str())
    }

    fn update_saved_messages(
        &mut self,
        change: impl FnOnce(&mut Vec<SavedMessage>),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.saved_messages);
        let saved = self.saved_messages.clone();
        let path = saved_messages_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_saved_messages_task, Task::ready(()));
        self.save_saved_messages_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        cx.notify();
    }

    pub fn toggle_saved_message(
        &mut self,
        chat_id: &str,
        entry: usize,
        text: String,
        from_agent: bool,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved_text(chat_id, entry) == Some(text.as_str());
        self.update_saved_messages(
            |saved_messages| {
                saved_messages
                    .retain(|message| !(message.chat_id == chat_id && message.entry == entry));
                if !saved {
                    saved_messages.push(SavedMessage {
                        chat_id: chat_id.to_string(),
                        entry,
                        text,
                        from_agent,
                        saved_at: now(),
                    });
                }
            },
            cx,
        );
    }

    pub fn update_session_metadata(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut SessionMetadata),
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.live.get(id).cloned() {
            session.update(cx, |session, cx| session.update_metadata(change, cx));
            return;
        }
        let Some(metadata) = self.sessions.iter_mut().find(|metadata| metadata.id == id) else {
            return;
        };
        change(metadata);
        let metadata = metadata.clone();
        let path = metadata_path(&self.directory, &metadata.id);
        let previous_write = self
            .metadata_writes
            .remove(&metadata.id)
            .unwrap_or_else(|| Task::ready(()));
        let write = cx.background_spawn(async move {
            previous_write.await;
            serde_json::to_vec_pretty(&metadata)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        self.metadata_writes.insert(id.to_string(), write);
        self.sort();
        cx.notify();
    }

    pub fn rename_session(&mut self, id: &str, title: String, cx: &mut Context<Self>) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.update_session_metadata(
            id,
            |metadata| {
                metadata.title = title;
                metadata.title_source = Some(TitleSource::User);
            },
            cx,
        );
    }

    /// Hides a chat from the list without deleting it. `auto` marks a chat the
    /// time rule archived, which the list offers to undo as one batch.
    pub fn set_archived(&mut self, id: &str, archived: bool, auto: bool, cx: &mut Context<Self>) {
        let at = archived.then(now);
        self.update_session_metadata(
            id,
            |metadata| {
                metadata.archived_at = at;
                metadata.auto_archived = archived && auto;
            },
            cx,
        );
    }

    /// The chats the time rule archived since the app started, newest batch only.
    pub fn last_auto_archive(&self) -> &[String] {
        &self.last_auto_archive
    }

    pub fn undo_auto_archive(&mut self, cx: &mut Context<Self>) {
        let ids = std::mem::take(&mut self.last_auto_archive);
        for id in ids {
            self.set_archived(&id, false, false, cx);
        }
        cx.emit(StoreEvent::AutoArchiveUndone);
        cx.notify();
    }

    /// Archives chats nobody has written in for a while, so a long list stays
    /// readable without hiding anything the user pinned, named or is using.
    pub fn auto_archive_sweep(&mut self, cx: &mut Context<Self>) {
        let settings = AgentChatSettings::get_global(cx);
        if !settings.auto_archive {
            return;
        }
        let days = settings.auto_archive_days;
        let busy: HashSet<String> = self
            .live
            .iter()
            .filter(|(_, session)| {
                let session = session.read(cx);
                session.is_working() || !session.pending_questions.is_empty()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let ids = auto_archive_candidates(&self.sessions, now(), days, &busy);
        if ids.is_empty() {
            return;
        }
        for id in &ids {
            self.set_archived(id, true, true, cx);
        }
        self.last_auto_archive = ids.clone();
        cx.emit(StoreEvent::AutoArchived { ids });
        cx.notify();
    }

    pub fn set_pinned(&mut self, id: &str, pinned: bool, cx: &mut Context<Self>) {
        self.update_session_metadata(id, |metadata| metadata.pinned = pinned, cx);
    }

    pub fn fork_session(
        &mut self,
        id: &str,
        side_chat: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let opening = self.open_session(id, cx);
        cx.spawn(async move |this, cx| {
            let parent = opening.await?;
            this.update(cx, |this, cx| {
                let (parent_metadata, mut entries, parent_working) =
                    parent.read_with(cx, |parent, cx| {
                        let mut entries = parent.transcript.serialize(cx);
                        if parent.is_working()
                            && let Some(last_user) = entries
                                .iter()
                                .rposition(|entry| matches!(entry, SerializedEntry::User { .. }))
                        {
                            entries.truncate(last_user);
                        }
                        (parent.metadata.clone(), entries, parent.is_working())
                    });
                let mut metadata = SessionMetadata::new(
                    parent_metadata.kind,
                    parent_metadata.cwd.clone(),
                    parent_metadata.settings.clone(),
                );
                metadata.parent_id = Some(parent_metadata.id.clone());
                metadata.settings.permission = parent_metadata.settings.permission;
                metadata.side_chat = side_chat;
                metadata.project_root = parent_metadata.project_root.clone();
                metadata.branch = parent_metadata.branch.clone();
                metadata.fork_context = fork_context(&entries);
                if !parent_working {
                    metadata.fork_source = parent_metadata.native_session_id.clone();
                }
                let parent_title = if parent_metadata.title.is_empty() {
                    NEW_CHAT_TITLE.to_string()
                } else {
                    parent_metadata.title.clone()
                };
                let template = if side_chat {
                    entries.clear();
                    SIDE_CHAT_NOTICE
                } else {
                    metadata.title = fork_title(&parent_metadata.title, &this.sessions);
                    metadata.title_source = Some(TitleSource::Agent);
                    FORKED_NOTICE
                };
                let notice = i18n::format(
                    SharedString::new_static(template),
                    &[("title", &parent_title)],
                );
                entries.push(SerializedEntry::Notice {
                    text: notice.to_string(),
                    is_error: false,
                });
                Ok(this.insert_session(metadata, SavedTranscript::EntriesOnly(entries), cx))
            })?
        })
    }

    fn insert_session(
        &mut self,
        metadata: SessionMetadata,
        saved: SavedTranscript,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let languages = self.languages.clone();
        let directory = self.directory.clone();
        let harness = self.harness(metadata.kind);
        let session = cx.new(|cx| {
            let mut session =
                AgentSession::new(directory, harness, metadata.clone(), saved, languages, cx);
            session.touch(cx);
            session
        });
        self.sessions.push(metadata);
        self.sort();
        self.track(session.clone(), cx);
        session
    }

    /// Chats the agent's own app saved for `cwd`, minus the ones Wu runs itself.
    pub fn external_sessions(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<ExternalSession>>> {
        let harness = self.harness(kind);
        let listing = spawn_agent_work(cx, async move { harness.external_sessions(&cwd).await });
        cx.spawn(async move |this, cx| {
            let sessions = listing.await??;
            this.read_with(cx, |this, _| {
                let own: HashSet<&str> = this
                    .sessions
                    .iter()
                    .filter_map(|metadata| metadata.native_session_id.as_deref())
                    .collect();
                sessions
                    .into_iter()
                    .filter(|session| !own.contains(session.id.as_str()))
                    .collect()
            })
        })
    }

    /// The agent copies the saved chat on the first message, so the original stays as it was.
    pub fn continue_external(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        external: ExternalSession,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let harness = self.harness(kind);
        let history = spawn_agent_work(cx, {
            let cwd = cwd.clone();
            let id = external.id.clone();
            async move { harness.external_history(&cwd, &id).await }
        });
        cx.spawn(async move |this, cx| {
            let events = history.await??;
            this.update(cx, |this, cx| {
                let mut metadata =
                    SessionMetadata::new(kind, cwd, this.new_chat_settings(kind, cx));
                metadata.title = agent_title(&external.title);
                metadata.title_source = Some(TitleSource::Agent);
                metadata.fork_source = Some(external.id);
                let session =
                    this.insert_session(metadata, SavedTranscript::EntriesOnly(Vec::new()), cx);
                session.update(cx, |session, cx| {
                    session.load_external_history(events, kind.label().to_owned(), cx)
                });
                session
            })
        })
    }

    pub fn create_session(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        self.create_session_in(kind, cwd, None, None, None, cx)
    }

    /// Creates a chat that starts from settings the caller picked, such as the
    /// harness and model of the chat the user was already looking at.
    pub fn create_session_with_settings(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        settings: RunSettings,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        self.create_session_in(kind, cwd, None, None, Some(settings), cx)
    }

    pub fn create_session_in(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        project_root: Option<PathBuf>,
        branch: Option<String>,
        settings: Option<RunSettings>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let settings = settings.unwrap_or_else(|| self.new_chat_settings(kind, cx));
        let mut metadata = SessionMetadata::new(kind, cwd, settings);
        metadata.project_root = project_root.filter(|root| *root != metadata.cwd);
        metadata.branch = branch;
        let languages = self.languages.clone();
        let directory = self.directory.clone();
        let harness = self.harness(kind);
        let session = cx.new(|cx| {
            AgentSession::new(
                directory,
                harness,
                metadata.clone(),
                SavedTranscript::EntriesOnly(Vec::new()),
                languages,
                cx,
            )
        });
        self.sessions.push(metadata);
        self.sort();
        self.track(session.clone(), cx);
        session
    }

    pub fn open_session(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        if let Some(session) = self.live.get(id) {
            return Task::ready(Ok(session.clone()));
        }
        let Some(metadata) = self
            .sessions
            .iter()
            .find(|metadata| metadata.id == id)
            .cloned()
        else {
            return Task::ready(Err(anyhow::anyhow!("chat {id} not found")));
        };
        let directory = self.directory.clone();
        cx.spawn(async move |this, cx| {
            let path = entries_path(&directory, &metadata.id);
            let entries = cx
                .background_spawn(async move {
                    match std::fs::read(&path) {
                        Ok(json) => serde_json::from_slice::<SavedTranscript>(&json)
                            .context("failed to parse the chat transcript"),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            Ok(SavedTranscript::EntriesOnly(Vec::new()))
                        }
                        Err(error) => Err(error).context("failed to read the chat transcript"),
                    }
                })
                .await?;
            this.update(cx, |this, cx| {
                if let Some(session) = this.live.get(&metadata.id) {
                    return Ok(session.clone());
                }
                if !this.sessions.iter().any(|known| known.id == metadata.id) {
                    anyhow::bail!("chat {} was deleted", metadata.id);
                }
                let languages = this.languages.clone();
                let harness = this.harness(metadata.kind);
                let pending_write = this.metadata_writes.remove(&metadata.id);
                let session = cx.new(|cx| {
                    let mut session =
                        AgentSession::new(directory, harness, metadata, entries, languages, cx);
                    if let Some(pending_write) = pending_write {
                        session.save_metadata_task = pending_write;
                    }
                    session
                });
                this.track(session.clone(), cx);
                Ok(session)
            })?
        })
    }

    pub fn delete_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut pending_writes = self
            .live
            .remove(id)
            .map(|session| session.update(cx, |session, cx| session.close_for_deletion(cx)))
            .unwrap_or_default();
        pending_writes.extend(self.metadata_writes.remove(id));
        self.sessions.retain(|metadata| metadata.id != id);
        if self
            .saved_messages
            .iter()
            .any(|message| message.chat_id == id)
        {
            self.update_saved_messages(|saved| saved.retain(|message| message.chat_id != id), cx);
        }
        let id = id.to_string();
        let directory = self.directory.clone();
        cx.background_spawn(async move {
            futures::future::join_all(pending_writes).await;
            let _guard = FILE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for path in [
                metadata_path(&directory, &id),
                entries_path(&directory, &id),
            ] {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => log::error!("failed to delete {}: {error}", path.display()),
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn models_discovered(&self, kind: AgentKind) -> Option<&[Model]> {
        self.catalogs
            .get(&kind)
            .filter(|catalog| catalog.loaded && !catalog.models.is_empty())
            .map(|catalog| catalog.models.as_slice())
    }

    fn track(&mut self, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        let id = session.read(cx).metadata.id.clone();
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&session, |this, session, event, cx| match event {
            SessionEvent::MetadataChanged => {
                let metadata = session.read(cx).metadata.clone();
                // A native fork copies the parent as it is at the fork's first run, so it must not have moved on.
                let stale_forks: Vec<String> = this
                    .sessions
                    .iter()
                    .filter(|fork| {
                        fork.parent_id.as_deref() == Some(metadata.id.as_str())
                            && fork.fork_source.is_some()
                            && fork.native_session_id.is_none()
                            && metadata.updated_at >= fork.created_at
                    })
                    .map(|fork| fork.id.clone())
                    .collect();
                if let Some(known) = this
                    .sessions
                    .iter_mut()
                    .find(|known| known.id == metadata.id)
                {
                    *known = metadata;
                }
                for fork in stale_forks {
                    this.update_session_metadata(&fork, |fork| fork.fork_source = None, cx);
                }
                this.sort();
                cx.notify();
            }
            SessionEvent::SettingsChanged => {
                let session = session.read(cx);
                let (kind, settings) = (session.kind(), session.settings().clone());
                this.remember_settings(kind, settings, cx);
            }
            SessionEvent::Finished { errored } => {
                let id = session.read(cx).metadata.id.clone();
                cx.emit(StoreEvent::SessionFinished {
                    id,
                    errored: *errored,
                });
            }
            SessionEvent::NeedsInput => {
                let id = session.read(cx).metadata.id.clone();
                cx.emit(StoreEvent::SessionNeedsInput { id });
            }
        })
        .detach();
        self.live.insert(id, session);
        cx.notify();
    }

    fn sort(&mut self) {
        self.sessions
            .sort_by_key(|metadata| std::cmp::Reverse(metadata.updated_at));
    }
}

async fn fetch_plan_usage(
    harness_id: HarnessId,
    request: Task<
        std::result::Result<
            std::result::Result<agent_harness::usage::UsageRequest, String>,
            gpui_tokio::JoinError,
        >,
    >,
    http: Arc<dyn http_client::HttpClient>,
) -> std::result::Result<PlanUsage, String> {
    use futures::AsyncReadExt as _;
    let request = request.await.map_err(|error| error.to_string())??;
    let mut builder = http_client::Request::builder()
        .method(http_client::Method::GET)
        .uri(request.url);
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    let unavailable =
        |error: anyhow::Error| t!("Usage unavailable: {error}", error = error).to_string();
    let http_request = builder
        .body(http_client::AsyncBody::empty())
        .map_err(|error| unavailable(error.into()))?;
    let mut response = http.send(http_request).await.map_err(unavailable)?;
    if !response.status().is_success() {
        return Err(agent_harness::usage::status_message(
            response.status().as_u16(),
        ));
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .map_err(|error| unavailable(error.into()))?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).map_err(|error| unavailable(error.into()))?;
    request
        .parse(harness_id, &json)
        .ok_or_else(|| t!("Usage unavailable: unexpected response").to_string())
}

fn load_all_metadata(directory: &Path) -> Result<Vec<SessionMetadata>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("failed to list saved chats"),
    };
    let mut sessions = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let is_metadata = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".meta.json"));
        if !is_metadata {
            continue;
        }
        let parsed = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|json| Ok(serde_json::from_slice::<SessionMetadata>(&json)?))
            .with_context(|| format!("failed to load {}", path.display()));
        if let Some(metadata) = parsed.log_err() {
            sessions.push(metadata);
        }
    }
    // Bound chat metadata: when the total is over budget, drop only old,
    // archived, unpinned chats that no fork refers to. Active chats are never
    // removed. The same function is unit-tested for those exclusions.
    let with_sizes: Vec<(SessionMetadata, u64)> = sessions
        .iter()
        .map(|metadata| {
            let bytes = std::fs::metadata(metadata_path(directory, &metadata.id))
                .map(|info| info.len())
                .unwrap_or(0);
            (metadata.clone(), bytes)
        })
        .collect();
    let candidates = metadata_cleanup_candidates(
        &with_sizes,
        now(),
        30,
        MAX_TOTAL_METADATA_BYTES,
    );
    for id in candidates {
        let meta_path = metadata_path(directory, &id);
        let entries_path = entries_path(directory, &id);
        for path in [meta_path, entries_path] {
            if let Err(error) = std::fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("failed to prune chat metadata {}: {error}", path.display());
            }
        }
        sessions.retain(|metadata| metadata.id != id);
    }
    Ok(sessions)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn bounded_snapshot_truncates_detail_but_keeps_the_numbers() {
        let retained = (0..40)
            .map(|_index| RetainedItem {
                kind: RetainedKind::Other,
                summary: "x".repeat(200),
            })
            .collect();
        let snapshot = bounded_snapshot(ContextSnapshot {
            tokens: Some(1_000),
            window: Some(2_000),
            captured_at: 42,
            retained,
            active_files: (0..100).map(|index| format!("src/{index}.rs")).collect(),
            ..Default::default()
        });
        assert_eq!(snapshot.tokens, Some(1_000));
        assert_eq!(snapshot.window, Some(2_000));
        assert_eq!(snapshot.captured_at, 42);
        assert_eq!(snapshot.retained.len(), MAX_RETAINED_ITEMS);
        assert!(snapshot.retained.iter().all(|item| item.summary.len() <= MAX_SUMMARY_CHARS));
        assert_eq!(snapshot.active_files.len(), MAX_ACTIVE_FILES);
    }

    #[test]
    fn retained_items_keep_high_value_kinds_first() {
        let kinds = [
            RetainedKind::ToolOutput,
            RetainedKind::Task,
            RetainedKind::RecentTurn,
            RetainedKind::CodeEdit,
        ];
        let retained = kinds
            .into_iter()
            .map(|kind| RetainedItem {
                kind,
                summary: String::new(),
            })
            .collect();
        let snapshot = bounded_snapshot(ContextSnapshot {
            retained,
            ..Default::default()
        });
        assert_eq!(snapshot.retained[0].kind, RetainedKind::Task);
        assert_eq!(snapshot.retained[1].kind, RetainedKind::CodeEdit);
    }

    fn new_metadata_for_test() -> SessionMetadata {
        let mut metadata = SessionMetadata::new(
            AgentKind::Claude,
            PathBuf::new(),
            RunSettings::default(),
        );
        metadata.id.clear();
        metadata
    }

    #[test]
    fn metadata_cleanup_only_touches_old_archived_unpinned_unreferenced_chats() {
        let now = 2_000_000;
        let day = 86_400;
        let sessions = vec![
            (
                SessionMetadata {
                    id: "stale".into(),
                    archived_at: Some(now - 40 * day),
                    updated_at: now - 40 * day,
                    ..new_metadata_for_test()
                },
                1_000,
            ),
            (
                SessionMetadata {
                    id: "active".into(),
                    archived_at: None,
                    updated_at: now - 100 * day,
                    ..new_metadata_for_test()
                },
                1_000,
            ),
            (
                SessionMetadata {
                    id: "recent".into(),
                    archived_at: Some(now - 2 * day),
                    updated_at: now - 2 * day,
                    ..new_metadata_for_test()
                },
                1_000,
            ),
            (
                SessionMetadata {
                    id: "pinned".into(),
                    archived_at: Some(now - 40 * day),
                    updated_at: now - 40 * day,
                    pinned: true,
                    ..new_metadata_for_test()
                },
                1_000,
            ),
        ];
        assert!(metadata_cleanup_candidates(&sessions, now, 30, MAX_TOTAL_METADATA_BYTES).is_empty());
        let candidates = metadata_cleanup_candidates(&sessions, now, 30, 3_000);
        assert_eq!(candidates, ["stale"]);
    }

    #[test]
    fn tombstone_drops_detail_without_losing_the_marker() {
        let snapshot = ContextSnapshot {
            tokens: Some(3_000),
            before_tokens: Some(10_000),
            manual: true,
            captured_at: 99,
            retained: vec![RetainedItem {
                kind: RetainedKind::CodeEdit,
                summary: "kept edit".into(),
            }],
            ..Default::default()
        };
        let tombstone = snapshot.to_tombstone();
        assert!(tombstone.retained.is_empty());
        assert!(tombstone.active_files.is_empty());
        assert_eq!(tombstone.tokens, Some(3_000));
        assert_eq!(tombstone.before_tokens, Some(10_000));
        assert!(tombstone.manual);
        assert_eq!(tombstone.captured_at, 99);
    }

    #[test]
    fn snapshot_history_keeps_eight_markers() {
        let mut snapshots = Vec::new();
        for index in 0..12 {
            append_snapshot(
                &mut snapshots,
                ContextSnapshot {
                    tokens: Some(index),
                    retained: vec![RetainedItem {
                        kind: RetainedKind::Task,
                        summary: "kept".into(),
                    }],
                    ..Default::default()
                },
            );
        }
        assert_eq!(snapshots.len(), 8);
        assert_eq!(snapshots.first().and_then(|entry| entry.tokens), Some(4));
        assert_eq!(snapshots.last().and_then(|entry| entry.tokens), Some(11));
    }

    #[test]
    fn snapshot_history_tombstones_the_oldest_detail_under_pressure() {
        let mut snapshots = Vec::new();
        for index in 0..40 {
            append_snapshot(
                &mut snapshots,
                ContextSnapshot {
                    tokens: Some(index),
                    retained: vec![RetainedItem {
                        kind: RetainedKind::CodeEdit,
                        summary: "x".repeat(MAX_SUMMARY_CHARS),
                    }],
                    active_files: (0..MAX_ACTIVE_FILES)
                        .map(|file| format!("src/{}/{file}.rs", "nested".repeat(200)))
                        .collect(),
                    ..Default::default()
                },
            );
        }
        assert!(snapshots.iter().any(|entry| entry.is_tombstone()));
        assert!(snapshots.last().is_some_and(|entry| !entry.is_tombstone()));
        let bytes: usize = snapshots.iter().map(ContextSnapshot::estimated_bytes).sum();
        assert!(bytes <= MAX_SESSION_SNAPSHOT_BYTES);
    }

    /// The fake Claude CLI shared with `agent_harness`, built on first use.
    fn fake_claude() -> PathBuf {
        agent_fixtures::fake_claude().to_path_buf()
    }

    /// A config directory beside the fixtures, so the fake never reads a real
    /// `~/.claude`.
    fn claude_config() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../agent_harness/tests/fixtures/claude-config")
    }

    pub(crate) fn new_store(directory: &Path, cx: &mut TestAppContext) -> Entity<AgentStore> {
        cx.executor().allow_parking();
        // SAFETY: tests in this crate only ever set these variables to the same fixtures.
        unsafe {
            std::env::set_var("CLAUDE_CODE_EXECUTABLE", fake_claude());
            std::env::set_var("CLAUDE_CONFIG_DIR", claude_config());
        }
        cx.update(|cx| {
            gpui_tokio::init(cx);
            if !cx.has_global::<settings::SettingsStore>() {
                let settings = settings::SettingsStore::test(cx);
                cx.set_global(settings);
            }
        });
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor.clone()));
        cx.new(|cx| AgentStore::new(directory.into(), languages, cx))
    }

    pub(crate) fn run_until(
        cx: &mut TestAppContext,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the agent never reached the expected state");
    }

    #[gpui::test]
    async fn says_once_when_claude_did_not_start_in_auto(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let notices = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, cx| {
                summarize(session.entries(), cx)
                    .into_iter()
                    .filter(|entry| entry.starts_with("notice: Auto mode isn't available"))
                    .count()
            })
        };
        let reported = |mode: &str| {
            vec![AgentEvent::PermissionModeReported {
                mode: mode.to_string(),
            }]
        };
        feed_events(&session, reported("auto"), cx);
        assert_eq!(notices(cx), 0);
        feed_events(&session, reported("default"), cx);
        feed_events(&session, reported("default"), cx);
        assert_eq!(notices(cx), 1);
    }

    #[gpui::test]
    async fn saved_chats_load_only_while_agent_chat_is_on(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(|settings| settings.model = Some("opus".into()), cx)
        });
        cx.run_until_parked();

        update_chat_settings(cx, |content| content.enabled = Some(false));
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        let saved = |cx: &mut TestAppContext| {
            reopened.read_with(cx, |store, _| store.sessions_metadata().count())
        };
        assert_eq!(saved(cx), 0);

        reopened.update(cx, |store, cx| store.load_saved_chats(cx));
        cx.run_until_parked();
        assert_eq!(saved(cx), 1);
    }

    #[test]
    fn each_agent_is_updated_at_most_once_per_interval() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let attempts = agent_updates_path(&directory.path().join("missing"));
        assert!(claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(!claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(claim_update_attempt(&attempts, AgentKind::Codex));

        let interval_old = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs()
            - AGENT_UPDATE_INTERVAL.as_secs();
        std::fs::write(&attempts, format!(r#"{{"claude":{interval_old}}}"#))
            .expect("write attempts");
        assert!(claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(!claim_update_attempt(&attempts, AgentKind::Claude));
    }

    #[gpui::test]
    async fn saved_chats_open_before_the_chat_list_finishes_loading(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let id = session_id(&session, cx);
        cx.run_until_parked();

        let reopened_store = new_store(directory.path(), cx);
        let reopened = reopened_store
            .update(cx, |store, cx| {
                store.open_saved_session(id.clone().into(), cx)
            })
            .await
            .expect("chat reopens");
        assert_eq!(session_id(&reopened, cx), id);
    }

    #[gpui::test]
    async fn a_chosen_permission_mode_stays_with_its_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        assert_eq!(
            session.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::Auto
        );
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let id = session_id(&session, cx);
        cx.run_until_parked();

        let reopened_store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let reopened = reopened_store
            .update(cx, |store, cx| store.open_session(&id, cx))
            .await
            .expect("chat reopens");
        assert_eq!(
            reopened.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::FullAccess
        );
        let fresh = reopened_store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        assert_eq!(
            fresh.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::Auto,
            "new chats always start in auto"
        );
    }

    #[gpui::test]
    async fn answers_reach_the_agent_and_withdrawals_are_reported(_cx: &mut TestAppContext) {
        let answer = || {
            vec![UserInputAnswer {
                question_id: "q".into(),
                labels: vec!["A".into()],
            }]
        };

        let (agent_tx, agent_rx) = tokio::sync::oneshot::channel();
        let (chat_tx, chat_rx) = tokio::sync::oneshot::channel();
        chat_tx.send(answer()).unwrap();
        assert!(!agent_stopped_waiting(agent_tx, chat_rx).await);
        assert_eq!(agent_rx.await.unwrap(), answer());

        let (agent_tx, agent_rx) = tokio::sync::oneshot::channel();
        let (chat_tx, chat_rx) = tokio::sync::oneshot::channel::<Vec<UserInputAnswer>>();
        drop(agent_rx);
        assert!(agent_stopped_waiting(agent_tx, chat_rx).await);
        assert!(chat_tx.is_closed());

        let (agent_tx, agent_rx) = tokio::sync::oneshot::channel();
        let (chat_tx, chat_rx) = tokio::sync::oneshot::channel();
        drop(chat_tx);
        assert!(!agent_stopped_waiting(agent_tx, chat_rx).await);
        assert!(agent_rx.await.is_err());
    }

    #[gpui::test]
    async fn withdrawn_questions_leave_the_picker(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        let pending = |id: &str, responder| PendingQuestion {
            questions: vec![UserInputQuestion {
                id: id.into(),
                header: "Choice".into(),
                question: "Pick one".into(),
                options: vec!["A".into()],
                multi_select: false,
                prefill: None,
                multiline: false,
                accepts_typed_answer: false,
            }],
            responder,
        };
        let (withdrawn_tx, withdrawn_rx) = tokio::sync::oneshot::channel();
        let (waiting_tx, _waiting_rx) = tokio::sync::oneshot::channel();
        drop(withdrawn_rx);
        session.update(cx, |session, cx| {
            session
                .pending_questions
                .push(pending("withdrawn", Some(withdrawn_tx)));
            session
                .pending_questions
                .push(pending("waiting", Some(waiting_tx)));
            session.pending_questions.push(pending("local", None));
            session.drop_withdrawn_questions(cx);
            let ids: Vec<&str> = session
                .pending_questions()
                .iter()
                .map(PendingQuestion::id)
                .collect();
            assert_eq!(ids, ["waiting", "local"]);
        });
    }

    #[test]
    fn only_allow_or_deny_permission_requests_count_as_tool_permissions() {
        let question = |options: &[&str]| PendingQuestion {
            questions: vec![UserInputQuestion {
                id: "q".into(),
                header: agent_harness::claude::PERMISSION_HEADER.into(),
                question: "Proceed?".into(),
                options: options.iter().map(|option| option.to_string()).collect(),
                multi_select: false,
                prefill: None,
                multiline: false,
                accepts_typed_answer: false,
            }],
            responder: None,
        };
        assert!(question(&["Allow", "Deny"]).is_tool_permission());
        assert!(!question(&["Yes", "No"]).is_tool_permission());
    }

    #[gpui::test]
    async fn agent_activity_is_reported_per_project(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let working_root = directory.path().join("working");
        let waiting_root = directory.path().join("waiting");
        let idle_root = directory.path().join("idle");
        let working = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, working_root.clone(), cx)
        });
        let waiting = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, waiting_root.clone(), cx)
        });
        store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, idle_root.clone(), cx)
        });
        working.update(cx, |session, _| session.working = true);
        waiting.update(cx, |session, _| {
            session.working = true;
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
        });

        store.read_with(cx, |store, cx| {
            let activity = |roots: &[PathBuf]| store.agent_activity_in(roots, cx);
            assert_eq!(
                activity(std::slice::from_ref(&working_root)),
                Some(workspace::AgentActivity::Working)
            );
            assert_eq!(
                activity(std::slice::from_ref(&waiting_root)),
                Some(workspace::AgentActivity::NeedsInput)
            );
            assert_eq!(
                activity(&[working_root.clone(), waiting_root.clone()]),
                Some(workspace::AgentActivity::NeedsInput)
            );
            assert_eq!(activity(std::slice::from_ref(&idle_root)), None);
            assert_eq!(activity(&[directory.path().to_path_buf()]), None);
        });
    }

    #[gpui::test]
    async fn agent_activity_changes_are_announced_only_when_they_change(cx: &mut TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let changes = cx.update(|cx| {
            let changes = cx.new(|_| workspace::AgentActivityChanges);
            cx.set_global(workspace::ProjectAgentActivity {
                activity: project_agent_activity,
                changes: changes.clone(),
            });
            announce_activity_changes(&store, cx);
            changes
        });
        let announcements = Rc::new(Cell::new(0));
        let _subscription = cx.update(|cx| {
            let announcements = announcements.clone();
            cx.observe(&changes, move |_, _| {
                announcements.set(announcements.get() + 1)
            })
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 0, "a new idle chat changes nothing");

        session.update(cx, |session, cx| {
            session.working = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 1);

        session.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(
            announcements.get(),
            1,
            "streaming updates alone are not announced"
        );

        session.update(cx, |session, cx| {
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 2);
    }

    #[gpui::test]
    async fn picked_settings_become_the_default_for_new_chats(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let first = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        first.update(cx, |session, cx| {
            session.update_settings(
                |settings| {
                    settings.model = Some("gpt-5.6-sol".into());
                    settings.reasoning = Some(ReasoningLevel::High);
                },
                cx,
            )
        });
        cx.run_until_parked();
        let second = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        second.read_with(cx, |session, _| {
            assert_eq!(session.settings().model.as_deref(), Some("gpt-5.6-sol"));
            assert_eq!(session.settings().reasoning, Some(ReasoningLevel::High));
        });
        let claude = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        claude.read_with(cx, |session, _| {
            assert_eq!(session.settings(), &RunSettings::default())
        });
    }

    #[gpui::test]
    async fn context_usage_keeps_known_fields_across_partial_reports(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(20_000),
                    window: None,
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: None,
                    window: Some(200_000),
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(50_000),
                    window: Some(0),
                },
                cx,
            );
        });
        session.read_with(cx, |session, _| {
            let context = session.context().expect("context measured");
            assert_eq!(context.tokens, Some(50_000));
            assert_eq!(context.window, Some(200_000));
            assert_eq!(context.fraction(), Some(0.25));
        });
    }

    fn last_reply(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> String {
        session.read_with(cx, |session, cx| {
            session
                .entries()
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    Entry::Assistant { markdown, .. } => {
                        Some(markdown.read(cx).source().to_string())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    async fn agent_titles_replace_the_first_message_but_not_a_rename(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Opencode, directory.path().to_path_buf(), cx)
        });
        let prompt = "Can you look at why login redirects twice after the session expires?";
        let title_changed = |title: &str| AgentEvent::TitleChanged {
            title: title.into(),
        };
        let id = session.update(cx, |session, cx| {
            session
                .transcript
                .push_user(prompt.into(), Vec::new(), Vec::new());
            session.metadata.title = title_from(prompt);
            session.metadata.title_source = Some(TitleSource::Auto);
            session.apply_event(title_changed("Fix double login redirect"), cx);
            assert_eq!(session.metadata.title, "Fix double login redirect");
            assert_eq!(session.metadata.title_source, Some(TitleSource::Agent));
            session.apply_event(title_changed("Something else"), cx);
            assert_eq!(session.metadata.title, "Fix double login redirect");
            session.metadata.title = title_from(prompt);
            session.metadata.title_source = Some(TitleSource::Auto);
            session.metadata.id.clone()
        });
        store.update(cx, |store, cx| {
            store.rename_session(&id, "Login bug".into(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(title_changed("Fix double login redirect"), cx);
            assert_eq!(session.metadata.title, "Login bug");
        });
    }

    #[test]
    fn a_first_message_names_a_chat_after_its_files_and_words() {
        let prompt = Prompt {
            text: "选中代码：`crates/store/src/order.rs` L1-L20（共 20 行）\n\nfn main() {}".into(),
            title_hint: Some("@crates/store/src/order.rs L1-L20 解释这段代码".into()),
            ..Default::default()
        };
        assert_eq!(title_for_prompt(&prompt), "src/order.rs · 解释这段代码");
    }

    #[test]
    fn a_project_digest_on_its_own_names_nothing() {
        let prompt = Prompt {
            text: "项目摘要 · 20 文件\n\ncrates/store/src/order.rs\ncrates/store/src/cart.rs".into(),
            title_hint: Some("@digest 20".into()),
            ..Default::default()
        };
        assert_eq!(title_for_prompt(&prompt), "");
    }

    #[test]
    fn an_attachment_names_a_chat_that_has_no_file_chip() {
        let prompt = Prompt {
            text: "看看这个".into(),
            attachments: vec![PathBuf::from("/w/src/store/order.rs")],
            title_hint: Some("看看这个".into()),
            ..Default::default()
        };
        assert_eq!(title_for_prompt(&prompt), "store/order.rs · 看看这个");
    }

    fn auto_archive_metadata(id: &str, title: &str, updated_at: i64) -> SessionMetadata {
        let mut metadata =
            SessionMetadata::new(AgentKind::Claude, PathBuf::from("/w"), RunSettings::default());
        metadata.id = id.to_string();
        metadata.title = title.to_string();
        metadata.updated_at = updated_at;
        metadata
    }

    const DAY: i64 = 86_400;

    #[test]
    fn the_time_rule_archives_old_chats_but_never_pinned_empty_or_busy_ones() {
        let now = 1_700_000_000;
        let mut sessions = Vec::new();
        for index in 0..31 {
            sessions.push(auto_archive_metadata(
                &format!("old-{index}"),
                "chat",
                now - 31 * DAY,
            ));
        }
        let mut pinned = auto_archive_metadata("pinned", "chat", now - 400 * DAY);
        pinned.pinned = true;
        sessions.push(pinned);
        sessions.push(auto_archive_metadata("empty", "", now - 400 * DAY));
        sessions.push(auto_archive_metadata("fresh", "chat", now - 5 * DAY));
        sessions.push(auto_archive_metadata("working", "chat", now - 400 * DAY));
        let mut archived = auto_archive_metadata("already", "chat", now - 400 * DAY);
        archived.archived_at = Some(now - DAY);
        sessions.push(archived);

        let busy: HashSet<String> = ["working".to_string()].into_iter().collect();
        let ids = auto_archive_candidates(&sessions, now, 30, &busy);

        assert_eq!(ids.len(), 31);
        for skipped in ["pinned", "empty", "fresh", "working", "already"] {
            assert!(
                !ids.iter().any(|id| id.as_str() == skipped),
                "{skipped} was archived"
            );
        }
        assert!(ids.iter().any(|id| id == "old-0"));
    }

    #[test]
    fn the_time_rule_waits_until_the_list_is_long_enough() {
        let now = 1_700_000_000;
        let sessions: Vec<SessionMetadata> = (0..29)
            .map(|index| {
                auto_archive_metadata(&format!("chat-{index}"), "chat", now - 90 * DAY)
            })
            .collect();
        assert!(auto_archive_candidates(&sessions, now, 30, &HashSet::default()).is_empty());

        let mut sessions = sessions;
        sessions.push(auto_archive_metadata("fresh", "chat", now - DAY));
        assert_eq!(
            auto_archive_candidates(&sessions, now, 30, &HashSet::default()).len(),
            29
        );
    }

    #[test]
    fn the_time_rule_archives_the_oldest_chats_first() {
        let now = 1_700_000_000;
        let sessions: Vec<SessionMetadata> = (0..60)
            .map(|index| {
                auto_archive_metadata(
                    &format!("chat-{index:02}"),
                    "chat",
                    now - (40 + i64::from(index)) * DAY,
                )
            })
            .collect();
        let ids = auto_archive_candidates(&sessions, now, 30, &HashSet::default());
        assert_eq!(ids.len(), AUTO_ARCHIVE_MAX_BATCH);
        assert_eq!(ids.first().map(String::as_str), Some("chat-59"));
        assert!(!ids.iter().any(|id| id == "chat-00"));
    }

    #[gpui::test]
    async fn loading_a_long_saved_list_archives_the_old_chats(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let now = now();
        let write = |id: &str, age_days: i64, pinned: bool| {
            let mut metadata = SessionMetadata::new(
                AgentKind::Claude,
                directory.path().to_path_buf(),
                RunSettings::default(),
            );
            metadata.id = id.to_string();
            metadata.title = format!("chat {id}");
            metadata.updated_at = now - age_days * DAY;
            metadata.pinned = pinned;
            std::fs::write(
                metadata_path(directory.path(), id),
                serde_json::to_vec(&metadata).expect("metadata serializes"),
            )
            .expect("metadata is written");
        };
        for index in 0..30 {
            write(&format!("old-{index}"), 31 + index, false);
        }
        write("fresh", 0, false);
        write("pinned", 60, true);

        let store = new_store(directory.path(), cx);
        cx.run_until_parked();

        store.read_with(cx, |store, cx| {
            let archived = store.last_auto_archive();
            assert_eq!(archived.len(), 30, "the 30 stale chats are archived");
            assert!(!archived.iter().any(|id| id == "fresh" || id == "pinned"));
            let saved: Vec<_> = store
                .sessions_in(&[directory.path().to_path_buf()], cx)
                .into_iter()
                .filter(|session| session.archived_at.is_some())
                .collect();
            assert_eq!(saved.len(), 30);
            assert!(saved.iter().all(|session| session.auto_archived));
        });
    }

    #[gpui::test]
    async fn undo_puts_the_auto_archived_batch_back(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let now = now();
        let write = |id: &str, age_days: i64| {
            let mut metadata = SessionMetadata::new(
                AgentKind::Claude,
                directory.path().to_path_buf(),
                RunSettings::default(),
            );
            metadata.id = id.to_string();
            metadata.title = format!("chat {id}");
            metadata.updated_at = now - age_days * DAY;
            std::fs::write(
                metadata_path(directory.path(), id),
                serde_json::to_vec(&metadata).expect("metadata serializes"),
            )
            .expect("metadata is written");
        };
        for index in 0..30 {
            write(&format!("old-{index}"), 31 + index);
        }
        write("fresh", 0);

        let store = new_store(directory.path(), cx);
        cx.run_until_parked();

        store.update(cx, |store, cx| {
            assert_eq!(store.last_auto_archive().len(), 30);
            store.undo_auto_archive(cx);
        });
        cx.run_until_parked();

        store.read_with(cx, |store, cx| {
            assert!(store.last_auto_archive().is_empty());
            let archived: Vec<_> = store
                .sessions_in(&[directory.path().to_path_buf()], cx)
                .into_iter()
                .filter(|session| session.archived_at.is_some())
                .collect();
            assert!(
                archived.is_empty(),
                "undo puts every chat of the batch back in the list"
            );
        });
    }

    #[gpui::test]
    async fn undo_leaves_a_chat_archived_by_hand_alone(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let now = now();
        let write = |id: &str, age_days: i64| {
            let mut metadata = SessionMetadata::new(
                AgentKind::Claude,
                directory.path().to_path_buf(),
                RunSettings::default(),
            );
            metadata.id = id.to_string();
            metadata.title = format!("chat {id}");
            metadata.updated_at = now - age_days * DAY;
            std::fs::write(
                metadata_path(directory.path(), id),
                serde_json::to_vec(&metadata).expect("metadata serializes"),
            )
            .expect("metadata is written");
        };
        for index in 0..30 {
            write(&format!("old-{index}"), 31 + index);
        }
        write("fresh", 0);

        let store = new_store(directory.path(), cx);
        cx.run_until_parked();

        store.update(cx, |store, cx| {
            assert_eq!(store.last_auto_archive().len(), 30);
            // Archived by hand after the sweep, so it is not part of the batch.
            store.set_archived("fresh", true, false, cx);
            store.undo_auto_archive(cx);
        });
        cx.run_until_parked();

        store.read_with(cx, |store, cx| {
            let archived: Vec<_> = store
                .sessions_in(&[directory.path().to_path_buf()], cx)
                .into_iter()
                .filter(|session| session.archived_at.is_some())
                .collect();
            assert_eq!(archived.len(), 1, "only the hand-archived chat stays");
            assert_eq!(archived[0].id, "fresh");
            assert!(!archived[0].auto_archived);
        });
    }

    #[gpui::test]
    async fn only_a_title_the_app_wrote_is_replaced(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let named = |hint: &str| Prompt {
            text: hint.to_string(),
            title_hint: Some(hint.to_string()),
            ..Default::default()
        };

        // A new chat takes its name from the first message.
        session.update(cx, |session, _| {
            session.retitle_from_first_message(&named("why does login redirect twice"))
        });
        session.read_with(cx, |session, _| {
            assert_eq!(session.metadata.title, "why does login redirect…");
            assert_eq!(session.metadata.title_source, Some(TitleSource::Auto));
        });

        // A name the user typed survives taking the message back and sending it again.
        session.update(cx, |session, cx| {
            session
                .transcript
                .push_user("why does login redirect twice".into(), Vec::new(), Vec::new());
            session.editable_prompt = Some("prompt".into());
            session.metadata.title = "登录重定向".into();
            session.metadata.title_source = Some(TitleSource::User);
            let prompt = session
                .edit_last_message(cx)
                .expect("the first message can be taken back");
            assert_eq!(session.metadata.title, "登录重定向");
            session.retitle_from_first_message(&prompt);
            assert_eq!(session.metadata.title, "登录重定向");
            session.retitle_from_first_message(&named("a completely different first message"));
            assert_eq!(session.metadata.title, "登录重定向");
        });
        session.read_with(cx, |session, _| {
            assert_eq!(session.metadata.title_source, Some(TitleSource::User))
        });

        // No source but Auto ever names a chat, even an unnamed one.
        for source in [
            Some(TitleSource::Agent),
            Some(TitleSource::User),
            None,
        ] {
            session.update(cx, |session, _| {
                session.metadata.title.clear();
                session.metadata.title_source = source;
                session.retitle_from_first_message(&named("explain the redirect"));
                assert_eq!(session.metadata.title, "", "a {source:?} title is never replaced");
                assert_eq!(session.metadata.title_source, source);
            });
        }

        // An automatic title is written once; a later message does not rename it.
        session.update(cx, |session, _| {
            session.metadata.title = "first name".into();
            session.metadata.title_source = Some(TitleSource::Auto);
            session.retitle_from_first_message(&named("second message"));
            assert_eq!(session.metadata.title, "first name");
        });
    }

    #[gpui::test]
    async fn compacting_label_follows_the_agent(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.working = true;
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            assert!(session.is_compacting());
            session.apply_event(AgentEvent::Compacting { active: false }, cx);
            assert!(!session.is_compacting());
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            session.apply_event(
                AgentEvent::Compacted {
                    tokens: None,
                    manual: false,
                },
                cx,
            );
            assert!(!session.is_compacting());
            assert!(!session.restart_on_next_send, "auto compaction keeps the process");
            assert_eq!(
                session.metadata.context.as_ref().and_then(|context| context.tokens),
                None
            );
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
            assert!(!session.is_compacting());
        });
    }

    #[gpui::test]
    async fn compact_now_sends_a_command_and_records_the_instructions(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.compact_now(
                "keep the redirect fix\nabout the retry path".into(),
                CompactionContext {
                    task: Some("fix the retry loop".into()),
                    diagnostics: Some(2),
                    ..Default::default()
                },
                cx,
            );
            let text = match session.entries().last() {
                Some(Entry::User { text, .. }) => text.to_string(),
                _ => String::new(),
            };
            assert!(text.starts_with("/compact keep the redirect fix"), "{text}");
            assert!(!text.contains('\n'), "the command stays on one line");
            let kind = session.pending_retained.first().map(|item| item.kind);
            assert_eq!(kind, Some(RetainedKind::Task));
            assert_eq!(
                session.pending_retained.first().map(|item| item.summary.as_str()),
                Some("keep the redirect fix about the retry path")
            );
            assert!(
                session.pending_retained.iter().any(|item| item.kind == RetainedKind::Diagnostic)
            );
        });
    }

    #[gpui::test]
    async fn automatic_compaction_retains_the_ide_context(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.set_compaction_context(CompactionContext {
                active_files: vec!["src/main.rs".into()],
                task: Some("finish the export".into()),
                branch: Some("feature".into()),
                ..Default::default()
            });
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            assert!(
                session.pending_retained.iter().any(|item| item.summary == "finish the export")
            );
            let snapshot = session.metadata.context.as_ref().expect("context is recorded");
            assert_eq!(snapshot.active_files, ["src/main.rs"]);
            assert_eq!(snapshot.branch.as_deref(), Some("feature"));
            assert_eq!(snapshot.trigger_fraction(), Some(0.75));
            session.apply_event(
                AgentEvent::Compacted {
                    tokens: Some(400),
                    manual: false,
                },
                cx,
            );
            let compacted = session.metadata.context.as_ref().expect("context is recorded");
            assert!(!compacted.manual);
            assert!(
                compacted.retained.iter().any(|item| item.summary == "finish the export")
            );
        });
    }

    #[gpui::test]
    async fn a_steer_started_after_a_turn_ends_counts_as_working(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
            assert!(!session.is_working());
            session.apply_event(
                AgentEvent::Steered {
                    assistant_message_id: None,
                    next_assistant_message_id: None,
                },
                cx,
            );
            assert!(session.is_working());
        });
    }

    #[gpui::test]
    async fn the_computer_stays_awake_while_an_agent_works(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        let set_working = |working: bool, cx: &mut TestAppContext| {
            session.update(cx, |session, cx| {
                let event = if working {
                    AgentEvent::Steered {
                        assistant_message_id: None,
                        next_assistant_message_id: None,
                    }
                } else {
                    AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }
                };
                session.apply_event(event, cx);
            });
            cx.run_until_parked();
        };
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        set_working(true, cx);
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        update_chat_settings(cx, |settings| settings.prevent_idle_sleep = Some(false));
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        update_chat_settings(cx, |settings| settings.prevent_idle_sleep = Some(true));
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        session.update(cx, |session, cx| {
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        session.update(cx, |session, cx| {
            session.pending_questions.clear();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        set_working(false, cx);
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
    }

    #[gpui::test]
    async fn a_stopped_message_can_be_edited_until_the_agent_changes_something(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let stopped_turn = |session: &Entity<AgentSession>, prompts, call, cx: &mut _| {
            feed_stopped_turn(session, "fix teh bug", prompts, call, cx)
        };
        let read = || ToolCall::ReadFile {
            path: "src/main.rs".into(),
        };
        let editable = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| session.editable_message())
        };

        stopped_turn(&session, 1, read(), cx);
        assert_eq!(editable(cx), Some(0));
        let prompt = session.update(cx, |session, cx| session.edit_last_message(cx));
        assert_eq!(
            prompt.map(|prompt| prompt.text),
            Some("fix teh bug".to_string())
        );
        session.read_with(cx, |session, _| {
            assert!(session.entries().is_empty());
            assert_eq!(
                session.metadata().dropped_prompt.as_deref(),
                Some("prompt-1")
            );
            assert_eq!(session.metadata().title, "");
        });

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(
            &session,
            1,
            ToolCall::Exec {
                command: "rm -rf build".into(),
            },
            cx,
        );
        assert_eq!(editable(cx), None);

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(&session, 2, read(), cx);
        assert_eq!(
            editable(cx),
            None,
            "a steered turn holds more than the last message"
        );

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(&session, 1, read(), cx);
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        assert_eq!(editable(cx), None);
        session.read_with(cx, |session, _| {
            assert_eq!(
                session.metadata().dropped_prompt,
                None,
                "the next run forgets it"
            );
        });
    }

    #[gpui::test]
    async fn a_turn_the_agent_starts_on_its_own_counts_as_working(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let done = || AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: None,
        };
        session.update(cx, |session, cx| {
            for wake in [
                AgentEvent::TextDelta {
                    text: "The build finished.".into(),
                },
                AgentEvent::ReasoningDelta {
                    text: "Checking the output".into(),
                },
                AgentEvent::ToolCall {
                    id: "tool-1".into(),
                    call: ToolCall::Exec {
                        command: "cat build.log".into(),
                    },
                },
            ] {
                session.apply_event(done(), cx);
                assert!(!session.is_working());
                session.apply_event(wake, cx);
                assert!(session.is_working());
                assert!(session.working_since().is_some());
            }
            session.apply_event(done(), cx);
            session.apply_event(
                AgentEvent::TaskFinished {
                    task_id: "task-1".into(),
                    status: DoneStatus::Completed,
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(10),
                    window: None,
                },
                cx,
            );
            assert!(!session.is_working());
        });
    }

    #[gpui::test]
    async fn a_chat_deleted_while_opening_stays_deleted(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let id = store.update(cx, |store, cx| {
            let session =
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, _| store.live.clear());
        let opening = store.update(cx, |store, cx| store.open_session(&id, cx));
        store.update(cx, |store, cx| store.delete_session(&id, cx));
        assert!(opening.await.is_err());
        store.read_with(cx, |store, _| assert!(!store.live.contains_key(&id)));
    }

    #[gpui::test]
    async fn background_tasks_follow_the_live_list(cx: &mut TestAppContext) {
        use agent_harness::{BackgroundTaskInfo, BackgroundTaskKind};
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let info = |task_id: &str, kind| BackgroundTaskInfo {
            task_id: task_id.into(),
            kind,
            description: String::new(),
        };
        feed_events(
            &session,
            vec![
                AgentEvent::TaskStarted {
                    task_id: "fg1".into(),
                    tool_use_id: Some("toolu_fg".into()),
                    kind: BackgroundTaskKind::Shell,
                    description: "Foreground command".into(),
                },
                AgentEvent::TaskStarted {
                    task_id: "bg1".into(),
                    tool_use_id: Some("toolu_bg".into()),
                    kind: BackgroundTaskKind::Shell,
                    description: "Run tests".into(),
                },
            ],
            cx,
        );
        let tasks = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| {
                session
                    .background_tasks()
                    .iter()
                    .map(|task| (task.task_id.clone(), task.description.clone(), task.tool_use_id.clone()))
                    .collect::<Vec<_>>()
            })
        };
        assert!(tasks(cx).is_empty(), "started tasks are not background work by themselves");
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![
                    info("bg1", BackgroundTaskKind::Shell),
                    info("a1", BackgroundTaskKind::Agent),
                ],
            }],
            cx,
        );
        assert_eq!(
            tasks(cx),
            [
                ("bg1".into(), "Run tests".into(), Some("toolu_bg".into())),
                ("a1".into(), String::new(), None),
            ]
        );
        feed_events(
            &session,
            vec![AgentEvent::TaskStarted {
                task_id: "a1".into(),
                tool_use_id: Some("toolu_agent".into()),
                kind: BackgroundTaskKind::Agent,
                description: "Explore".into(),
            }],
            cx,
        );
        assert_eq!(
            tasks(cx)[1],
            ("a1".into(), "Explore".into(), Some("toolu_agent".into())),
            "a start message after the list fills in the task"
        );
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![info("a1", BackgroundTaskKind::Agent)],
            }],
            cx,
        );
        assert_eq!(tasks(cx).len(), 1, "the list replaces the set even without an end message");
        feed_events(
            &session,
            vec![AgentEvent::TaskFinished {
                task_id: "a1".into(),
                status: DoneStatus::Completed,
            }],
            cx,
        );
        assert!(tasks(cx).is_empty());
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![info("bg2", BackgroundTaskKind::Shell)],
            }],
            cx,
        );
        session.update(cx, |session, cx| session.run_ended(cx));
        assert!(tasks(cx).is_empty(), "tasks end with the agent process");
    }

    #[gpui::test]
    async fn empty_reasoning_never_adds_a_thought(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_events(
            &session,
            vec![
                AgentEvent::ReasoningDelta {
                    text: String::new(),
                },
                AgentEvent::TextDelta {
                    text: "one ".into(),
                },
                AgentEvent::ReasoningDelta {
                    text: String::new(),
                },
                AgentEvent::TextDelta { text: "two".into() },
            ],
            cx,
        );
        assert_eq!(last_reply(&session, cx), "one two");
        session.read_with(cx, |session, _| {
            assert_eq!(session.entries().len(), 1);
        });
    }

    pub(crate) fn feed_user(session: &Entity<AgentSession>, text: &str, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| {
            session
                .transcript
                .push_user(text.to_string(), Vec::new(), Vec::new());
            cx.notify();
        });
    }

    pub(crate) fn feed_events(
        session: &Entity<AgentSession>,
        events: Vec<AgentEvent>,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, cx| {
            session.working = true;
            for event in events {
                session.apply_event(event, cx);
            }
        });
    }

    pub(crate) fn feed_stopped_turn(
        session: &Entity<AgentSession>,
        text: &str,
        prompts: usize,
        call: ToolCall,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, _| {
            session
                .transcript
                .push_user(text.into(), Vec::new(), Vec::new());
            session.metadata.title = title_from(text);
            session.turn_prompts = prompts;
            session.turn_prompt_id = None;
            session.editable_prompt = None;
            session.user_stopped = true;
        });
        feed_events(
            session,
            vec![
                AgentEvent::PromptRecorded {
                    id: "prompt-1".into(),
                },
                AgentEvent::PromptRecorded {
                    id: "prompt-2".into(),
                },
                AgentEvent::ToolCall {
                    id: "tool-1".into(),
                    call,
                },
                AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ],
            cx,
        );
    }

    pub(crate) fn feed_subagent(session: &Entity<AgentSession>, cx: &mut TestAppContext) {
        let child = |event| AgentEvent::Subagent {
            parent_tool_use_id: "spawn-1".into(),
            event: Box::new(event),
        };
        session.update(cx, |session, cx| {
            session.working = true;
            for event in [
                AgentEvent::ToolCall {
                    id: "spawn-1".into(),
                    call: ToolCall::Unknown {
                        name: "Agent: scan the repo".into(),
                        input: None,
                    },
                },
                child(AgentEvent::UserMessage {
                    text: "Scan the repo".into(),
                }),
                child(AgentEvent::TextDelta {
                    text: "Looking".into(),
                }),
                child(AgentEvent::ToolCall {
                    id: "child-tool".into(),
                    call: ToolCall::Exec {
                        command: "ls".into(),
                    },
                }),
            ] {
                session.apply_event(event, cx);
            }
        });
    }

    fn summarize(entries: &[Entry], cx: &App) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::User { text, .. } => format!("user: {text}"),
                Entry::Assistant { markdown, .. } => {
                    format!("assistant: {}", markdown.read(cx).source())
                }
                Entry::Thinking(markdown) => format!("thinking: {}", markdown.read(cx).source()),
                Entry::Tool(tool) => format!("tool {}: {:?}", tool.id, tool.status),
                Entry::Notice { text, .. } => format!("notice: {text}"),
                Entry::Image { path } => format!("image: {}", path.display()),
            })
            .collect()
    }

    #[gpui::test]
    async fn subagent_activity_gets_its_own_saved_transcript(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_subagent(&session, cx);
        session.read_with(cx, |session, cx| {
            assert_eq!(summarize(session.entries(), cx), ["tool spawn-1: Running"]);
            let subagent = session.subagent("spawn-1").expect("subagent recorded");
            assert_eq!(
                summarize(subagent.entries(), cx),
                [
                    "user: Scan the repo",
                    "assistant: Looking",
                    "tool child-tool: Running"
                ]
            );
            assert_eq!(subagent.status(), None);
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Subagent {
                    parent_tool_use_id: "spawn-1".into(),
                    event: Box::new(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }),
                },
                cx,
            );
            assert!(!session.subagent_running("spawn-1"));
        });

        let id = session_id(&session, cx);
        session.update(cx, |session, cx| session.touch(cx));
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        cx.run_until_parked();
        let reopened_store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let reopened = reopened_store
            .update(cx, |store, cx| store.open_session(&id, cx))
            .await
            .expect("chat reopens");
        reopened.read_with(cx, |session, cx| {
            let subagent = session.subagent("spawn-1").expect("subagent saved");
            assert_eq!(subagent.status(), Some(DoneStatus::Completed));
            assert_eq!(
                summarize(subagent.entries(), cx),
                [
                    "user: Scan the repo",
                    "assistant: Looking",
                    "tool child-tool: Canceled"
                ]
            );
        });
    }

    #[gpui::test]
    async fn a_background_subagent_runs_after_the_turn_that_spawned_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_subagent(&session, cx);
        session.update(cx, |session, cx| {
            let (steering, _) = tokio::sync::mpsc::channel(1);
            session.run = Some(ActiveRun {
                steering,
                interrupt: CancellationToken::new(),
                permission: tokio::sync::watch::channel(PermissionMode::Ask).0,
                _events: Task::ready(()),
            });
            for event in [
                AgentEvent::TaskStarted {
                    task_id: "agent-task".into(),
                    tool_use_id: Some("spawn-1".into()),
                    kind: agent_harness::BackgroundTaskKind::Agent,
                    description: "Scan the repo".into(),
                },
                AgentEvent::ToolResult {
                    id: "spawn-1".into(),
                    is_error: false,
                    output: Some("Started in the background".into()),
                    diff: None,
                },
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ] {
                session.apply_event(event, cx);
            }
            assert!(!session.is_working());
            assert!(session.subagent_running("spawn-1"));
            session.apply_event(
                AgentEvent::TaskFinished {
                    task_id: "agent-task".into(),
                    status: DoneStatus::Completed,
                },
                cx,
            );
            assert!(!session.subagent_running("spawn-1"));
        });
    }

    #[test]
    fn transcripts_saved_before_subagents_still_load() {
        let saved: SavedTranscript =
            serde_json::from_str(r#"[{"type":"user","text":"hi","at":1}]"#).expect("parses");
        assert!(matches!(saved, SavedTranscript::EntriesOnly(entries) if entries.len() == 1));
        let saved: SavedTranscript =
            serde_json::from_str(r#"{"entries":[],"subagents":[{"id":"a","entries":[]}]}"#)
                .expect("parses");
        assert!(
            matches!(saved, SavedTranscript::Current { subagents, .. } if subagents.len() == 1)
        );
        let saved: SavedTranscript =
            serde_json::from_str(r#"{"entries":[],"queue":[{"text":"later"}]}"#).expect("parses");
        assert!(matches!(saved, SavedTranscript::Current { queue, .. } if queue.len() == 1));
    }

    #[test]
    fn saved_compare_columns_round_trip() {
        let saved: SavedTranscript = serde_json::from_str(
            r#"{
                "entries": [],
                "columns": [{
                    "id": "column-1",
                    "kind": "codex",
                    "entries": [{"type":"user","text":"hi","at":1}],
                    "turn_usages": [{"turn":0,"input_tokens":10,"output_tokens":20}],
                    "status": "completed"
                }]
            }"#,
        )
        .expect("parses");
        let SavedTranscript::Current { columns, .. } = &saved else {
            panic!("expected the current transcript shape");
        };
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].kind, AgentKind::Codex);
        assert_eq!(columns[0].turn_usages.len(), 1);
        assert_eq!(columns[0].status, Some(DoneStatus::Completed));
        let json = serde_json::to_string(&saved).expect("serializes");
        let restored: SavedTranscript = serde_json::from_str(&json).expect("round-trips");
        let SavedTranscript::Current { columns, .. } = restored else {
            panic!("expected the current transcript shape");
        };
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].id, "column-1");
    }

    pub(crate) fn feed_column_events(
        session: &Entity<AgentSession>,
        column_id: &str,
        events: Vec<AgentEvent>,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, cx| {
            for event in events {
                session.apply_column_event(column_id, event, cx);
            }
        });
    }

    pub(crate) fn add_test_columns(session: &Entity<AgentSession>, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| {
            for (index, kind) in [AgentKind::Claude, AgentKind::Codex]
                .into_iter()
                .enumerate()
            {
                let id = format!("column-{index}");
                let mut column = CompareColumn {
                    id,
                    kind,
                    label: kind.label().into(),
                    model: None,
                    harness: kind.new_harness(),
                    transcript: Transcript::default(),
                    turn_usages: vec![TurnUsage {
                        turn: 0,
                        input_tokens: 10 + index as u64,
                        output_tokens: 20 + index as u64,
                    }],
                    working: false,
                    status: Some(DoneStatus::Completed),
                    native_session_id: None,
                    context_tokens: None,
                    run: None,
                };
                column.transcript.push_user("compare me".into(), Vec::new(), Vec::new());
                column.transcript.append_text(
                    &format!("answer from {kind:?}"),
                    false,
                    &session.languages.clone(),
                    cx,
                );
                session.columns.push(column);
            }
            cx.notify();
        });
    }

    #[gpui::test]
    async fn fan_out_gives_each_column_its_own_transcript_and_usage(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let harness = || -> Arc<dyn Harness> {
            Arc::new(ClaudeHarness::new().with_executable(fake_claude()))
        };
        session.update(cx, |session, cx| {
            session.fan_out_with_harnesses(
                Prompt::text("compare this"),
                vec![AgentKind::Claude, AgentKind::Codex],
                vec![harness(), harness()],
                cx,
            );
        });
        let ids = session.read_with(cx, |session, _| {
            session
                .columns()
                .iter()
                .map(|column| column.id().to_string())
                .collect::<Vec<_>>()
        });
        assert_eq!(ids.len(), 2);
        assert!(session.read_with(cx, |session, _| session.is_working()));
        for (index, id) in ids.iter().enumerate() {
            feed_column_events(
                &session,
                id,
                vec![
                    AgentEvent::TextDelta {
                        text: format!("reply {index}"),
                    },
                    AgentEvent::Usage {
                        input_tokens: (index as u64 + 1) * 10,
                        output_tokens: (index as u64 + 1) * 20,
                    },
                    AgentEvent::Usage {
                        input_tokens: 1,
                        output_tokens: 2,
                    },
                    AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    },
                ],
                cx,
            );
        }
        session.read_with(cx, |session, cx| {
            assert_eq!(session.columns().len(), 2);
            for (index, column) in session.columns().iter().enumerate() {
                let users: Vec<&str> = column
                    .entries()
                    .iter()
                    .filter_map(|entry| match entry {
                        Entry::User { text, .. } => Some(text.as_ref()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(users, ["compare this"]);
                let replies: Vec<String> = column
                    .entries()
                    .iter()
                    .filter_map(|entry| match entry {
                        Entry::Assistant { markdown, .. } => {
                            Some(markdown.read(cx).source().to_string())
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(replies, [format!("reply {index}")]);
                assert_eq!(column.status(), Some(DoneStatus::Completed));
                assert_eq!(column.turn_usages().len(), 1);
                assert_eq!(
                    column.turn_usages()[0].input_tokens,
                    (index as u64 + 1) * 10 + 1
                );
                assert_eq!(
                    column.turn_usages()[0].output_tokens,
                    (index as u64 + 1) * 20 + 2
                );
            }
            assert!(!session.is_working());
        });
    }

    fn user_texts(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
        session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    Entry::User { text, .. } => Some(text.to_string()),
                    _ => None,
                })
                .collect()
        })
    }

    fn update_chat_settings(
        cx: &mut TestAppContext,
        update: impl FnOnce(&mut settings::AgentChatSettingsContent),
    ) {
        cx.update(|cx| {
            <settings::SettingsStore as gpui::UpdateGlobal>::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    update(content.agent_chat.get_or_insert_default())
                })
            })
        });
    }

    #[gpui::test]
    async fn new_chats_start_with_the_default_effort_and_permission(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let remembered = RunSettings {
            model: Some("opus".into()),
            reasoning: Some(ReasoningLevel::Low),
            permission: PermissionMode::Ask,
            ..RunSettings::default()
        };
        let remembered_without_permission = RunSettings {
            permission: PermissionMode::Auto,
            ..remembered.clone()
        };
        store.update(cx, |store, cx| {
            store.remember_settings(AgentKind::Claude, remembered.clone(), cx);
            store.remember_settings(AgentKind::Codex, remembered.clone(), cx);
        });
        let new_chat_settings = |kind, cx: &mut TestAppContext| {
            store.update(cx, |store, cx| {
                let session = store.create_session(kind, directory.path().to_path_buf(), cx);
                session.read(cx).settings().clone()
            })
        };
        assert_eq!(
            new_chat_settings(AgentKind::Claude, cx),
            remembered_without_permission
        );

        update_chat_settings(cx, |content| {
            content.default_effort = Some(settings::AgentChatDefaultEffort::High);
            content.default_permission = Some(settings::AgentChatDefaultPermissionContent {
                claude_code: Some(settings::ClaudeCodePermissionDefault::Bypass),
                ..Default::default()
            });
        });
        let claude = new_chat_settings(AgentKind::Claude, cx);
        assert_eq!(claude.model.as_deref(), Some("opus"));
        assert_eq!(claude.reasoning, Some(ReasoningLevel::High));
        assert_eq!(claude.permission, PermissionMode::FullAccess);
        let codex = new_chat_settings(AgentKind::Codex, cx);
        assert_eq!(codex.reasoning, Some(ReasoningLevel::High));
        assert_eq!(codex.permission, PermissionMode::Auto);
    }

    #[test]
    fn effort_the_model_does_not_offer_falls_back_to_the_model_default() {
        let model = |id: &str, levels: Vec<ReasoningLevel>| Model {
            id: id.into(),
            label: id.into(),
            description: None,
            reasoning_levels: levels,
            options: Vec::new(),
        };
        let models = [
            model(
                "gpt",
                vec![
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                    ReasoningLevel::High,
                ],
            ),
            model("haiku", Vec::new()),
        ];
        let settings = |model: &str, reasoning| RunSettings {
            model: Some(model.into()),
            reasoning: Some(reasoning),
            ..RunSettings::default()
        };
        assert_eq!(
            reasoning_for_model(&settings("gpt", ReasoningLevel::Max), &models),
            Some(Some(ReasoningLevel::High))
        );
        assert_eq!(
            reasoning_for_model(&settings("gpt", ReasoningLevel::Low), &models),
            None
        );
        assert_eq!(
            reasoning_for_model(&settings("haiku", ReasoningLevel::High), &models),
            Some(None)
        );
        assert_eq!(
            reasoning_for_model(&settings("custom", ReasoningLevel::Max), &models),
            None
        );
    }

    #[gpui::test]
    async fn the_queue_continues_after_a_failed_turn_but_not_after_stop(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let done = |status| AgentEvent::Done {
            status,
            result: None,
            error: None,
            session_id: None,
        };
        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("after error"), cx);
            session.working = true;
            session.apply_event(done(DoneStatus::Errored), cx);
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("after error"));

        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("after stop"), cx);
            session.stop(cx);
            session.working = true;
            session.apply_event(done(DoneStatus::Interrupted), cx);
            session.run_ended(cx);
        });
        session.read_with(cx, |session, _| assert_eq!(session.queue().len(), 1));
    }

    pub(crate) fn enqueue(session: &Entity<AgentSession>, text: &str, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| session.enqueue(Prompt::text(text), cx));
    }

    fn saved_queue(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
        session.read_with(cx, |session, cx| match session.saved_transcript(cx) {
            SavedTranscript::Current { queue, .. } => {
                queue.into_iter().map(|prompt| prompt.text).collect()
            }
            SavedTranscript::EntriesOnly(_) => Vec::new(),
        })
    }

    #[gpui::test]
    async fn a_queued_message_being_edited_stays_saved_and_is_not_sent(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        enqueue(&session, "being edited", cx);
        enqueue(&session, "next up", cx);
        let edited_id = session.read_with(cx, |session, _| session.queue()[0].id);
        let prompt = session
            .update(cx, |session, cx| session.begin_queued_edit(edited_id, cx))
            .expect("queued message");
        assert_eq!(prompt.text, "being edited");
        assert_eq!(saved_queue(&session, cx), ["being edited", "next up"]);

        session.update(cx, |session, cx| {
            session.working = true;
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("next up"));
        assert_eq!(saved_queue(&session, cx), ["being edited"]);

        session.update(cx, |session, cx| {
            session.finish_queued_edit(edited_id, Some(Prompt::text("  ")), cx)
        });
        session.read_with(cx, |session, _| assert_eq!(session.editing_queued(), None));
        assert_eq!(saved_queue(&session, cx), ["being edited"]);
    }

    #[gpui::test]
    async fn retrying_keeps_unrelated_errors(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.transcript.push_notice("older crash".into(), true);
            session
                .transcript
                .push_user("failed".into(), Vec::new(), Vec::new());
            session.fail_run("could not start".into(), cx);
        });
        let index = session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .position(|entry| matches!(entry, Entry::User { undelivered: true, .. }))
                .expect("undelivered message")
        });
        session.update(cx, |session, cx| session.retry_undelivered(index, cx));
        session.read_with(cx, |session, cx| {
            let summary = summarize(session.entries(), cx);
            assert_eq!(summary[0], "notice: older crash");
            assert!(!summary.contains(&"notice: could not start".to_string()));
            assert_eq!(summary.iter().filter(|line| *line == "user: failed").count(), 1);
        });
    }

    #[gpui::test]
    async fn pins_and_names_are_saved_without_opening_the_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let id = store.update(cx, |store, cx| {
            let session = store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.update(cx, |session, cx| session.touch(cx));
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, _| store.live.clear());
        store.update(cx, |store, cx| {
            store.rename_session(&id, "  Renamed  ".into(), cx);
            store.set_pinned(&id, true, cx);
        });
        cx.run_until_parked();
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        reopened.read_with(cx, |store, cx| {
            let summary = &store.sessions_in(&[directory.path().to_path_buf()], cx)[0];
            assert_eq!(summary.title.as_ref(), "Renamed");
            assert!(summary.pinned);
        });
    }

    #[gpui::test]
    async fn saved_messages_toggle_persist_and_leave_with_their_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let id = store.update(cx, |store, cx| {
            let session =
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, cx| {
            store.toggle_saved_message(&id, 0, "fix the bug".into(), false, cx);
            store.toggle_saved_message(&id, 1, "Fixed it.".into(), true, cx);
            store.toggle_saved_message(&id, 1, "Fixed it.".into(), true, cx);
            store.toggle_saved_message(&id, 3, "Old reply".into(), true, cx);
            store.toggle_saved_message(&id, 3, "Old reply, then more".into(), true, cx);
        });
        cx.run_until_parked();
        let saved = |store: &Entity<AgentStore>, cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .saved_messages()
                    .iter()
                    .map(|message| (message.entry, message.text.clone()))
                    .collect::<Vec<_>>()
            })
        };
        let expected = vec![
            (0, "fix the bug".to_string()),
            (3, "Old reply, then more".to_string()),
        ];
        assert_eq!(saved(&store, cx), expected);
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        assert_eq!(saved(&reopened, cx), expected);

        reopened.update(cx, |store, cx| store.delete_session(&id, cx));
        assert!(saved(&reopened, cx).is_empty());
    }

    #[gpui::test]
    async fn messages_saved_with_the_chat_list_move_to_their_own_file(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let saved = serde_json::json!({
            "chat_id": "a",
            "entry": 2,
            "text": "Fixed it.",
            "from_agent": true,
            "saved_at": 1,
        });
        std::fs::write(
            chat_list_path(directory.path()),
            serde_json::json!({ "compact_rows": true, "saved_messages": [saved] }).to_string(),
        )
        .expect("chat list");
        let store = new_store(directory.path(), cx);
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.list_prefs().compact_rows);
            assert_eq!(store.saved_text("a", 2), Some("Fixed it."));
        });
        let file = |path: PathBuf| std::fs::read_to_string(path).expect("written");
        assert!(file(saved_messages_path(directory.path())).contains("Fixed it."));
        assert!(!file(chat_list_path(directory.path())).contains("Fixed it."));
    }

    #[test]
    fn chats_and_list_settings_saved_with_sections_or_archived_still_load() {
        let metadata: SessionMetadata = serde_json::from_value(serde_json::json!({
            "id": "a",
            "kind": "claude",
            "title": "",
            "cwd": "/tmp",
            "created_at": 1,
            "updated_at": 1,
            "native_session_id": null,
            "settings": {},
            "section": "old-section",
            "archived": true,
        }))
        .expect("old metadata loads");
        assert_eq!(metadata.id, "a");
        let prefs: ChatListPrefs = serde_json::from_value(serde_json::json!({
            "sections": [{ "id": "old-section", "name": "Later" }],
            "compact_rows": true,
        }))
        .expect("old list settings load");
        assert!(prefs.compact_rows);
    }

    #[gpui::test]
    async fn saved_chats_load_their_history_and_keep_its_context(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let exec = |command: &str| ToolCall::Exec {
            command: command.into(),
        };
        session.update(cx, |session, cx| {
            session.load_external_history(
                vec![
                    AgentEvent::UserMessage {
                        text: "Fix the bug".into(),
                    },
                    AgentEvent::ReasoningDelta {
                        text: "Check the tests".into(),
                    },
                    AgentEvent::ToolCall {
                        id: "t1".into(),
                        call: exec("cargo test"),
                    },
                    AgentEvent::ToolResult {
                        id: "t1".into(),
                        is_error: false,
                        output: None,
                        diff: None,
                    },
                    AgentEvent::TextDelta {
                        text: "Fixed.".into(),
                    },
                    AgentEvent::AssistantMessageCompleted {
                        assistant_message_id: String::new(),
                    },
                    AgentEvent::ToolCall {
                        id: "t2".into(),
                        call: exec("git push"),
                    },
                ],
                "Claude Code".into(),
                cx,
            )
        });
        session.read_with(cx, |session, cx| {
            assert_eq!(
                summarize(session.entries(), cx),
                [
                    "user: Fix the bug",
                    "thinking: Check the tests",
                    "tool t1: Completed",
                    "assistant: Fixed.",
                    "tool t2: Canceled",
                    "notice: Continued from a saved Claude Code chat",
                ]
            );
            let context = session.metadata().fork_context.clone().expect("history");
            assert!(context.contains("Fix the bug") && context.contains("Fixed."));
            assert!(!session.is_working());
        });
    }

    #[gpui::test]
    async fn forks_get_the_next_free_number(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let parent_id = session_id(&parent, cx);
        store.update(cx, |store, cx| {
            store.rename_session(&parent_id, "Chat".to_string(), cx)
        });

        let mut titles = Vec::new();
        for _ in 0..2 {
            let fork = store
                .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
                .await
                .expect("fork");
            titles.push(fork.read_with(cx, |fork, _| fork.metadata().title.clone()));
        }
        let fork_of_fork_id = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .map(|fork| session_id(&fork, cx))
            .expect("fork");
        let fork_of_fork = store
            .update(cx, |store, cx| store.fork_session(&fork_of_fork_id, false, cx))
            .await
            .expect("fork of fork");
        titles.push(fork_of_fork.read_with(cx, |fork, _| fork.metadata().title.clone()));

        assert_eq!(titles, ["Chat (2)", "Chat (3)", "Chat (5)"]);
    }

    #[gpui::test]
    async fn unlisted_models_stay_pickable_after_switching_away(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let ids = |selected: &str, cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .picker_models(AgentKind::Codex, Some(selected))
                    .into_iter()
                    .map(|model| model.id)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(ids("gpt-6.1-sol", cx), ["gpt-6.1-sol"]);

        store.update(cx, |store, _| {
            store.remember_unlisted_model(AgentKind::Codex, "gpt-6.1-sol")
        });
        assert_eq!(ids("gpt-6-astra", cx), ["gpt-6-astra", "gpt-6.1-sol"]);
        assert_eq!(ids("gpt-6.1-sol", cx), ["gpt-6.1-sol"]);
    }

    #[gpui::test]
    async fn claude_reply_streams_into_the_transcript_and_is_saved(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:happy", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });

        session.read_with(cx, |session, cx| {
            assert_eq!(session.metadata().title, "scenario:happy");
            assert_eq!(
                session.metadata().native_session_id.as_deref(),
                Some("sess-1")
            );
            assert_eq!(
                session.metadata().turn_usages,
                [TurnUsage {
                    turn: 0,
                    input_tokens: 10,
                    output_tokens: 20,
                }]
            );
            let summary: Vec<String> = session
                .entries()
                .iter()
                .map(|entry| match entry {
                    Entry::User { text, .. } => format!("user: {text}"),
                    Entry::Assistant { markdown, .. } => {
                        format!("assistant: {}", markdown.read(cx).source())
                    }
                    Entry::Thinking(markdown) => {
                        format!("thinking: {}", markdown.read(cx).source())
                    }
                    Entry::Tool(tool) => format!("tool {}: {:?}", tool.id, tool.status),
                    Entry::Notice { text, .. } => format!("notice: {text}"),
                    Entry::Image { path } => format!("image: {}", path.display()),
                })
                .collect();
            assert_eq!(
                summary,
                [
                    "user: scenario:happy",
                    "thinking: pondering",
                    "assistant: Hello",
                    "tool tool-1: Completed",
                    "tool tool-2: Failed",
                ]
            );
        });

        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        let saved_entries = entries_path(directory.path(), &session_id(&session, cx));
        run_until(cx, |_| saved_entries.exists());
        let summaries = store.read_with(cx, |store, cx| {
            store.sessions_in(&[directory.path().to_path_buf()], cx)
        });
        assert_eq!(summaries.len(), 1);
        assert!(!summaries[0].working);
    }

    #[gpui::test]
    async fn permissions_and_questions_wait_for_the_user(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:askuser", cx)
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.pending_questions().is_empty())
        });
        let permission_id = session.read_with(cx, |session, _| {
            let pending = &session.pending_questions()[0];
            assert!(pending.is_permission());
            assert_eq!(pending.questions[0].question, "Run `ls`?");
            pending.id().to_string()
        });
        session.update(cx, |session, cx| {
            session.answer_permission(&permission_id, true, cx)
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session
                    .pending_questions()
                    .first()
                    .is_some_and(|pending| !pending.is_permission())
            })
        });
        let (question_id, answers) = session.read_with(cx, |session, _| {
            let pending = &session.pending_questions()[0];
            let answers = pending
                .questions
                .iter()
                .map(|question| UserInputAnswer {
                    question_id: question.id.clone(),
                    labels: vec!["B".into()],
                })
                .collect::<Vec<_>>();
            (pending.id().to_string(), answers)
        });
        session.update(cx, |session, cx| session.answer(&question_id, answers, cx));

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
        session.read_with(cx, |session, _| {
            assert!(session.pending_questions().is_empty());
            assert!(
                !session
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, Entry::Notice { is_error: true, .. })),
                "the fixture reports an error unless both answers arrive"
            );
        });
    }

    #[gpui::test]
    async fn switching_to_full_access_approves_a_waiting_permission(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:askuser", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.pending_questions().is_empty())
        });

        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session
                    .pending_questions()
                    .first()
                    .is_some_and(|pending| !pending.is_permission())
            })
        });
    }

    #[gpui::test]
    async fn changed_settings_restart_the_agent_with_new_flags(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join(".args-fixture"), "").expect("write fixture");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| {
                    settings.model = Some("claude-opus-5-5".into());
                    settings.reasoning = Some(ReasoningLevel::High);
                },
                cx,
            );
            session.send_message("first", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
        let first = last_reply(&session, cx);
        assert!(first.contains("--model claude-opus-5-5"), "{first}");
        assert!(first.contains("--effort high"), "{first}");
        assert!(!first.contains("--resume"), "{first}");

        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.reasoning = Some(ReasoningLevel::Low),
                cx,
            );
            session.send_message("second", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) != first
        });
        let second = last_reply(&session, cx);
        assert!(second.contains("--effort low"), "{second}");
        assert!(second.contains("--resume=sess-args"), "{second}");
    }

    #[gpui::test]
    async fn manual_compaction_reloads_claude_on_the_next_message(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join(".compact-fixture"), "").expect("write fixture");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });

        for (message, expected) in [
            ("hello", "new first"),
            ("follow up", "new steer"),
            ("/compact", "new steer"),
            ("after compacting", "resumed first"),
            ("long task", "resumed steer"),
            ("after auto compaction", "resumed steer"),
            ("doomed", "resumed steer"),
        ] {
            let entries_before = session.read_with(cx, |session, _| session.entries().len());
            session.update(cx, |session, cx| session.send_message(message, cx));
            run_until(cx, |cx| {
                session.read_with(cx, |session, _| {
                    !session.is_working() && session.entries().len() > entries_before + 1
                })
            });
            assert_eq!(last_reply(&session, cx), expected, "reply to {message:?}");
        }
        session.read_with(cx, |session, _| {
            assert!(!session.is_compacting());
            assert_eq!(
                session.metadata.context.as_ref().and_then(|context| context.tokens),
                Some(150)
            );
            let notices: Vec<(&str, bool)> = session
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Notice { text, is_error } => Some((text.as_ref(), *is_error)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                notices,
                [
                    ("Context compacted.", false),
                    ("Context compacted.", false),
                    ("Couldn't compact the conversation: prompt_too_long", true),
                ]
            );
        });
    }

    #[gpui::test]
    async fn commands_are_never_glued_to_messages_sent_while_stopping(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        session.update(cx, |session, cx| {
            session.stop(cx);
            session.send_message("/compact", cx);
            session.send_message("scenario:happy", cx);
            assert_eq!(
                session.prompt_after_stop.as_ref().map(|prompt| prompt.text.as_str()),
                Some("/compact")
            );
            let queued: Vec<&str> = session
                .queue()
                .iter()
                .map(|queued| queued.prompt.text.as_str())
                .collect();
            assert_eq!(queued, ["scenario:happy"]);
            assert!(!session.can_steer(&Prompt::from("/compact".to_string())));
        });
    }

    fn use_quick_stopping_claude(store: &Entity<AgentStore>, cx: &mut TestAppContext) {
        store.update(cx, |store, _| {
            store.harnesses.insert(
                AgentKind::Claude,
                Arc::new(
                    ClaudeHarness::new()
                        .with_executable(fake_claude())
                        .with_graces(Duration::from_millis(50), Duration::from_millis(50)),
                ),
            );
        });
    }

    #[gpui::test]
    async fn message_sent_while_stopping_runs_after_the_stop(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        session.update(cx, |session, cx| {
            session.stop(cx);
            session.send_message("scenario:happy", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) == "Hello"
        });
    }

    #[gpui::test]
    async fn deleting_a_running_chat_removes_its_files_for_good(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        let id = session_id(&session, cx);
        let metadata_file = metadata_path(directory.path(), &id);
        run_until(cx, |_| metadata_file.exists());

        store.update(cx, |store, cx| store.delete_session(&id, cx));
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(1),
                    window: Some(2),
                },
                cx,
            );
            session.send_message("scenario:happy", cx);
        });
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        run_until(cx, |_| !metadata_file.exists());
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        cx.run_until_parked();
        assert!(!metadata_file.exists());
        assert!(!entries_path(directory.path(), &id).exists());
        session.read_with(cx, |session, _| assert!(!session.is_working()));
    }

    #[gpui::test]
    async fn claude_background_subagent_traffic_lands_in_its_transcript(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:wake", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| session.run.is_none() && !session.is_working())
        });
        session.read_with(cx, |session, cx| {
            let subagent = session.subagent("toolu_agent").expect("subagent recorded");
            assert_eq!(
                summarize(subagent.entries(), cx),
                ["assistant: sub working", "tool sub-t1: Completed"]
            );
            assert!(!summarize(session.entries(), cx).contains(&"assistant: sub working".into()));
        });
    }

    #[gpui::test]
    async fn messages_sent_while_working_steer_when_set_to(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        update_chat_settings(cx, |content| {
            content.while_working = Some(settings::AgentChatWhileWorking::Steer);
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| session.run.is_some())
        });
        session.update(cx, |session, cx| session.send_message("change of plan", cx));
        assert!(session.read_with(cx, |session, _| session.queue().is_empty()));
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "change of plan"]
        );
    }

    #[gpui::test]
    async fn messages_sent_while_working_queue_and_go_out_after_the_turn(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:interrupt", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| session.run.is_some()));
        session.update(cx, |session, cx| {
            session.send_message("first queued", cx);
            session.send_message("second queued", cx);
            session.send_message("third queued", cx);
        });
        let ids: Vec<u64> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.id).collect()
        });
        assert_eq!(ids.len(), 3);
        assert_eq!(user_texts(&session, cx), ["scenario:interrupt"]);
        session.update(cx, |session, cx| {
            session.move_queued(ids[2], 0, cx);
            session.remove_queued(ids[1], cx);
        });
        let prompt = session
            .update(cx, |session, cx| session.begin_queued_edit(ids[0], cx))
            .expect("queued message");
        session.update(cx, |session, cx| {
            session.finish_queued_edit(
                ids[0],
                Some(Prompt::text(format!("{} edited", prompt.text))),
                cx,
            )
        });
        let queued: Vec<String> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.prompt.text.clone()).collect()
        });
        assert_eq!(queued, ["third queued", "first queued edited"]);

        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
        });
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "third queued"]
        );
        session.read_with(cx, |session, _| {
            assert_eq!(session.queue().len(), 1);
            assert!(session.is_working());
        });
    }

    #[gpui::test]
    async fn send_now_shows_the_message_and_queue_order_survives_idle(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:interrupt", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| session.run.is_some()));
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        let id = session.read_with(cx, |session, _| session.queue()[0].id);
        session.update(cx, |session, cx| session.send_queued_now(id, cx));
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "scenario:happy"]
        );
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) == "Hello"
        });

        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("older"), cx);
            session.send_message("newer", cx);
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("older"));
        let queued: Vec<String> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.prompt.text.clone()).collect()
        });
        assert_eq!(queued, ["newer"]);
    }

    #[gpui::test]
    async fn forks_copy_history_and_send_it_with_their_first_message(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| parent.read_with(cx, |session, _| !session.is_working()));
        parent.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let parent_id = session_id(&parent, cx);

        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, cx| {
            let summary = summarize(fork.entries(), cx);
            assert_eq!(summary.first().map(String::as_str), Some("user: scenario:happy"));
            assert!(summary.last().is_some_and(|last| last.starts_with("notice: Forked from")));
            let context = fork.metadata().fork_context.clone().expect("history");
            assert!(context.contains("scenario:happy") && context.contains("Hello"));
            assert_eq!(fork.metadata().parent_id.as_deref(), Some(parent_id.as_str()));
            assert!(!fork.metadata().side_chat);
            assert_eq!(fork.settings().permission, PermissionMode::FullAccess);
        });

        let side = store
            .update(cx, |store, cx| store.fork_session(&parent_id, true, cx))
            .await
            .expect("side chat");
        side.read_with(cx, |side, cx| {
            assert_eq!(summarize(side.entries(), cx).len(), 1);
            assert!(side.metadata().side_chat);
            assert!(side.metadata().fork_context.is_some());
        });
        side.update(cx, |side, cx| side.send_message("scenario:happy", cx));
        run_until(cx, |cx| side.read_with(cx, |session, _| !session.is_working()));
        side.read_with(cx, |side, _| assert!(side.metadata().fork_context.is_none()));
    }

    async fn forked_from_finished_parent(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<AgentSession>) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        let parent_id = session_id(&parent, cx);
        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, _| {
            assert_eq!(fork.metadata().fork_source.as_deref(), Some("sess-1"));
            assert!(fork.metadata().fork_context.is_some());
        });
        (directory, fork)
    }

    #[gpui::test]
    async fn forks_continue_a_copy_of_the_agents_own_session(cx: &mut TestAppContext) {
        let (_directory, fork) = forked_from_finished_parent(cx).await;
        fork.update(cx, |fork, cx| fork.send_message("scenario:fork", cx));
        run_until(cx, |cx| {
            fork.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, cx| {
            assert!(!fork.run_failed(), "{:?}", summarize(fork.entries(), cx));
            assert_eq!(
                fork.metadata().native_session_id.as_deref(),
                Some("sess-forked")
            );
            assert!(fork.metadata().fork_source.is_none());
            assert!(fork.metadata().fork_context.is_none());
        });
    }

    #[gpui::test]
    async fn a_fork_drops_the_native_copy_once_its_parent_moves_on(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        let parent_id = session_id(&parent, cx);
        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, _| assert!(fork.metadata().fork_source.is_some()));

        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, _| {
            assert!(fork.metadata().fork_source.is_none());
            assert!(
                fork.metadata().fork_context.is_some(),
                "the fork keeps its own history"
            );
        });
    }

    #[gpui::test]
    async fn a_failed_native_fork_falls_back_to_sending_the_history(cx: &mut TestAppContext) {
        let (_directory, fork) = forked_from_finished_parent(cx).await;
        fork.update(cx, |fork, cx| {
            fork.send_message("scenario:fork-fallback", cx)
        });
        run_until(cx, |cx| {
            fork.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, cx| {
            let summary = summarize(fork.entries(), cx);
            assert!(!fork.run_failed(), "{summary:?}");
            assert!(
                !fork
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, Entry::Notice { is_error: true, .. })),
                "the failed attempt stays out of the chat: {summary:?}"
            );
            assert_eq!(
                fork.metadata().native_session_id.as_deref(),
                Some("sess-fallback")
            );
            assert!(fork.metadata().fork_source.is_none());
            assert!(fork.metadata().fork_context.is_none());
        });
    }

    #[gpui::test]
    async fn finished_runs_stay_unseen_until_viewed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| !session.is_working()));
        session.read_with(cx, |session, _| {
            assert_eq!(session.metadata().outcome, Some(ChatOutcome::Completed));
            assert!(session.metadata().unseen);
        });
        session.update(cx, |session, cx| session.mark_seen(cx));
        session.read_with(cx, |session, _| assert!(!session.metadata().unseen));
    }

    fn session_id(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> String {
        session.read_with(cx, |session, _| session.metadata().id.clone())
    }
}
