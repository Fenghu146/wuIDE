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

#[path = "session_compaction.rs"]
mod session_compaction;
#[path = "session_compare.rs"]
mod session_compare;
#[path = "session_store.rs"]
mod session_store;

#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;

pub(crate) use session_compaction::*;
pub(crate) use session_compare::*;
pub(crate) use session_store::*;

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) use super::session_tests::*;
}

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
/// Token usage measured for one user turn, shown beside that turn on the
/// session timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub turn: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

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
    /// What the worktree looked like before recent turns, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<crate::checkpoint::TurnCheckpoint>,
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
            checkpoints: Vec::new(),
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
    /// Held while the turn runs; dropped when the turn ends, because a run
    /// can stay open and idle after its last turn.
    lease: Option<crate::checkpoint::RunLease>,
    _events: Task<()>,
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
    /// A turn is taking its checkpoint; its run has not started yet.
    starting_run: bool,
    /// Counts turn starts, so a checkpoint that lands late cannot launch a turn
    /// that was stopped or replaced meanwhile.
    start_generation: u64,
    /// A restore is writing the worktree; new turns wait for it.
    restoring: bool,
    /// Where turn checkpoints are kept. Tests point this at a temporary folder.
    checkpoint_store: PathBuf,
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
            starting_run: false,
            start_generation: 0,
            restoring: false,
            checkpoint_store: crate::checkpoint::store_root(),
            save_metadata_task: Task::ready(()),
            save_entries_task: Task::ready(()),
        }
    }

    pub fn metadata(&self) -> &SessionMetadata {
        &self.metadata
    }

    /// Points checkpoints at another folder. Tests use it so they never write
    /// to the user's data directory.
    #[cfg(test)]
    pub(crate) fn set_checkpoint_store(&mut self, store: PathBuf) {
        self.checkpoint_store = store;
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

    /// True while a checkpoint restore writes the worktree.
    pub fn is_restoring(&self) -> bool {
        self.restoring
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
        // A turn that is still taking its checkpoint has no run to steer, so a
        // new message waits instead of starting a second run on the worktree.
        if self.starting_run
            || self.restoring
            || (self.working && (steering_command || merging_command))
        {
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
            if new_turn {
                // The run stayed open after its last turn, so the next turn
                // edits files in the same process. It needs a checkpoint too,
                // so send only after the capture finishes.
                self.start_run(prompt, Some(steer), cx);
                return;
            }
            if run.steering.try_send(steer).is_ok() {
                self.turn_prompts += 1;
                cx.notify();
                return;
            }
            self.run = None;
        }
        self.start_run(prompt, None, cx);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.prompt_after_stop = None;
        // A turn waiting for its checkpoint must not start after this, and a
        // checkpoint that lands later must not revive it.
        self.starting_run = false;
        self.start_generation += 1;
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

    /// Records a checkpoint in the session, or logs why there is none.
    fn record_turn_checkpoint(
        &mut self,
        turn: usize,
        checkpoint: anyhow::Result<crate::checkpoint::TurnCheckpoint>,
        cx: &mut Context<Self>,
    ) {
        let checkpoint = match checkpoint {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                log::info!("no file checkpoint for turn {turn}: {error:#}");
                return;
            }
        };
        self.metadata
            .checkpoints
            .retain(|existing| existing.turn != turn);
        let checkpoint_root = checkpoint.root.clone();
        self.metadata.checkpoints.push(checkpoint);
        self.metadata
            .checkpoints
            .sort_by_key(|checkpoint| checkpoint.turn);
        let extra = self
            .metadata
            .checkpoints
            .len()
            .saturating_sub(crate::checkpoint::MAX_CHECKPOINTS);
        if extra > 0 {
            self.metadata.checkpoints.drain(..extra);
        }
        let oldest_turn = if self.metadata.checkpoints.len() == crate::checkpoint::MAX_CHECKPOINTS {
            self.metadata.checkpoints.first().map(|checkpoint| checkpoint.turn)
        } else {
            None
        };
        self.save_metadata_and_prune_checkpoint(
            oldest_turn.map(|turn| (self.checkpoint_store.clone(), checkpoint_root, turn)),
            cx,
        );
    }

    pub fn checkpoint_for_turn(&self, turn: usize) -> Option<crate::checkpoint::TurnCheckpoint> {
        self.metadata
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.turn == turn)
            .cloned()
    }

    pub fn restore_checkpoint(
        &mut self,
        checkpoint: crate::checkpoint::TurnCheckpoint,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<crate::checkpoint::RestoreReport>> {
        if self.restoring {
            return Task::ready(Err(anyhow::anyhow!("a restore is already running")));
        }
        self.restoring = true;
        let store = self.checkpoint_store.clone();
        let restore = cx.background_spawn(async move {
            crate::checkpoint::restore(&store, &checkpoint).await
        });
        cx.spawn(async move |this, cx| {
            let report = restore.await;
            // A partial restore may have left a mixed worktree. Keep queued
            // prompts available for the user to send manually after inspection.
            this.update(cx, |this, cx| {
                this.restoring = false;
                if report.as_ref().is_ok_and(|report| report.failed.is_empty()) {
                    this.send_next_queued(cx);
                }
                cx.notify();
            })
            .log_err();
            report
        })
    }

    /// Takes the turn's checkpoint first, then starts the agent.
    ///
    /// The agent can edit files as soon as its run starts. A checkpoint taken
    /// after that moment would contain the agent's own edits, so the run waits
    /// for the capture to finish, whether it succeeded or not.
    fn start_run(
        &mut self,
        prompt: Prompt,
        steer: Option<SteerMessage>,
        cx: &mut Context<Self>,
    ) {
        let turn = self
            .transcript
            .entries
            .iter()
            .filter(|entry| matches!(entry, Entry::User { .. }))
            .count()
            .saturating_sub(1);
        let worktree = self.metadata.cwd.clone();
        let session_id = self.metadata.id.clone();
        let store = self.checkpoint_store.clone();
        // A retained run with background work already owns a read lease. A
        // second acquisition could deadlock behind a writer waiting for that
        // very lease; keep the existing guard alive through capture.
        let retained_lease = if steer.is_some() {
            self.run.as_ref().and_then(|run| run.lease.clone())
        } else {
            None
        };
        let capture = cx.background_spawn(async move {
            // A restore in any chat of this worktree writes the same files, so
            // the turn holds the worktree lease from before its checkpoint is
            // taken until its run ends.
            let lease = match retained_lease {
                Some(lease) => lease,
                None => crate::checkpoint::RunLease::acquire(&worktree).await,
            };
            let checkpoint =
                crate::checkpoint::capture(&store, &worktree, &session_id, turn).await;
            (lease, checkpoint)
        });
        self.start_generation += 1;
        let generation = self.start_generation;
        self.starting_run = true;
        cx.spawn(async move |this, cx| {
            let (lease, checkpoint) = capture.await;
            this.update(cx, |this, cx| {
                if this.deleted || this.start_generation != generation {
                    // Stopped, replaced by a newer turn, or closed while the
                    // checkpoint was taken: this turn must not start.
                    return;
                }
                this.record_turn_checkpoint(turn, checkpoint, cx);
                match steer {
                    Some(steer) => this.steer_new_turn(prompt, steer, lease, cx),
                    None => this.begin_run(prompt, lease, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sends the first message of a turn to a run that stayed open after its
    /// last turn. Only called after the turn's checkpoint is saved.
    fn steer_new_turn(
        &mut self,
        prompt: Prompt,
        steer: SteerMessage,
        lease: crate::checkpoint::RunLease,
        cx: &mut Context<Self>,
    ) {
        self.starting_run = false;
        let mut lease = Some(lease);
        let sent = if let Some(run) = &mut self.run {
            // The open run takes the lease before the turn reaches it, so it
            // cannot edit while a restore writes the worktree.
            if let Some(lease) = lease.take() {
                run.lease = Some(lease);
            }
            if run.steering.try_send(steer).is_ok() {
                true
            } else {
                // The run closed: take the lease back for the new run.
                lease = run.lease.take();
                false
            }
        } else {
            false
        };
        if sent {
            self.turn_prompts = 1;
            self.turn_prompt_id = None;
            cx.notify();
            return;
        }
        // The run closed while the checkpoint was taken, so this message starts
        // a run of its own with the checkpoint just recorded.
        self.run = None;
        let Some(lease) = lease else {
            return;
        };
        self.begin_run(prompt, lease, cx);
    }

    /// Starts the agent. Only [`AgentSession::start_run`] calls this, after the
    /// turn's checkpoint is saved.
    fn begin_run(
        &mut self,
        prompt: Prompt,
        lease: crate::checkpoint::RunLease,
        cx: &mut Context<Self>,
    ) {
        self.starting_run = false;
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
            deepseek_api_key: crate::deepseek_api_key(cx),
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
        let worktree = self.metadata.cwd.clone();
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
                        // A run that stays open after its turn can work again
                        // on a later event, so it takes the worktree lease
                        // again before that event lands.
                        let needs_lease = this
                            .update(cx, |this, _| {
                                this.run
                                    .as_ref()
                                    .is_some_and(|run| run.lease.is_none())
                            })
                            .unwrap_or(false);
                        if needs_lease {
                            let lease = crate::checkpoint::RunLease::acquire(&worktree).await;
                            let kept = this
                                .update(cx, |this, _| {
                                    if let Some(run) = &mut this.run {
                                        run.lease = Some(lease);
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if !kept {
                                return;
                            }
                        }
                        let applied = this.update(cx, |this, cx| {
                            this.apply_event(event, cx);
                            this.working
                                || !this.background_tasks.is_empty()
                                || !this.known_tasks.is_empty()
                        });
                        match applied {
                            Ok(working) => {
                                // A turn that ended lets go of the lease; the
                                // run can stay open and idle.
                                if !working {
                                    this.update(cx, |this, _| {
                                        if let Some(run) = &mut this.run {
                                            run.lease = None;
                                        }
                                    })
                                    .log_err();
                                }
                                Ok(())
                            }
                            Err(error) => Err(error),
                        }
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
            lease: Some(lease),
            _events: events,
        });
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
            self.start_run(prompt, None, cx);
            cx.notify();
            return;
        }
        match self.prompt_after_stop.take() {
            Some(prompt) if !self.deleted => {
                self.working = true;
                self.working_since = Some(Instant::now());
                self.start_run(prompt, None, cx);
            }
            _ => {
                if self.starting_run {
                    // The next turn is still taking its checkpoint. Keep the
                    // session busy until that turn starts, so nothing reads the
                    // worktree as idle and offers a restore in between.
                    cx.notify();
                    return;
                }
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
                // Hand the worktree back before a queued turn tries to take
                // a fresh lease. A waiting restore gets to finish first.
                if self.background_tasks.is_empty()
                    && self.known_tasks.is_empty()
                    && let Some(run) = &mut self.run
                {
                    run.lease = None;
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
            AgentEvent::Compacting { active } => self.apply_compacting(active, cx),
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
                self.apply_compacted(tokens, manual, cx)
            }
            AgentEvent::ContextUsage { tokens, window } => {
                self.apply_context_usage(tokens, window, cx)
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

    pub(crate) fn push_notice(&mut self, text: String, is_error: bool, cx: &mut Context<Self>) {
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
        let deepseek_api_key = crate::deepseek_api_key(cx);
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
        self.save_metadata_and_prune_checkpoint(None, cx);
    }

    fn save_metadata_and_prune_checkpoint(
        &mut self,
        checkpoint_prune: Option<(PathBuf, PathBuf, usize)>,
        cx: &mut Context<Self>,
    ) {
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
            let saved = serde_json::to_vec_pretty(&metadata)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json));
            match saved {
                Ok(()) => {
                    if let Some((store, root, oldest_turn)) = checkpoint_prune {
                        crate::checkpoint::prune_saved(&store, &root, &metadata.id, oldest_turn).await;
                    }
                }
                Err(error) => log::error!("could not save chat metadata: {error:#}"),
            }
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
