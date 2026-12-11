use super::*;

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

pub(crate) const MAX_RETAINED_ITEMS: usize = 12;
pub(crate) const MAX_SUMMARY_CHARS: usize = 120;
pub(crate) const MAX_ACTIVE_FILES: usize = 40;
pub(crate) const MAX_COMPACT_INSTRUCTIONS_CHARS: usize = 900;
pub(crate) const MAX_COMPACT_DIGEST_CHARS: usize = 400;
pub(crate) const MAX_COMPACT_TASK_CHARS: usize = 160;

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

pub(crate) const MAX_SNAPSHOTS_PER_SESSION: usize = 8;
pub(crate) const MAX_SESSION_SNAPSHOT_BYTES: usize = 256 * 1024;

impl ContextSnapshot {
    pub(super) fn estimated_bytes(&self) -> usize {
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

impl AgentSession {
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
}

impl AgentSession {
    pub(super) fn apply_compacting(&mut self, active: bool, cx: &mut Context<Self>) {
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

    pub(super) fn apply_compacted(&mut self, tokens: Option<u64>, manual: bool, cx: &mut Context<Self>) {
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

    pub(super) fn apply_context_usage(&mut self, tokens: Option<u64>, window: Option<u64>, cx: &mut Context<Self>) {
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
}
