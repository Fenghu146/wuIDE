use agent_harness::{PermissionMode, ReasoningLevel};
use gpui::App;
use settings::{
    AgentChatAgent, AgentChatDefaultEffort, AgentChatWhileWorking, AutoCompactMode,
    ClaudeCodePermissionDefault,
    CodexPermissionDefault, ContextTokens, DockSide, OpencodePermissionDefault, RegisterSetting,
    Settings,
};
pub use settings::{AgentChatModelPickerLayout, AgentChatSendKey};

use crate::AgentKind;

#[derive(Clone, Debug, RegisterSetting)]
pub struct AgentChatSettings {
    pub enabled: bool,
    pub dock: DockSide,
    pub chat_panel_dock: DockSide,
    pub send_with: AgentChatSendKey,
    pub compact_transcript: bool,
    pub inject_repo_map_digest: bool,
    pub model_picker: AgentChatModelPickerLayout,
    pub dictation: bool,
    pub sound_when_done: bool,
    pub sound_when_needs_input: bool,
    pub sound_on_error: bool,
    pub notifications: bool,
    pub notify_only_in_background: bool,
    pub auto_compact_tokens: Option<u64>,
    pub auto_compact_mode: AutoCompactMode,
    pub default_effort: Option<ReasoningLevel>,
    default_permissions: Vec<(AgentKind, PermissionMode)>,
    agents: Vec<AgentKind>,
    pub deepseek_api_key: Option<String>,
    first_run_setup_seen: FirstRunSetupSeen,
    pub steer_while_working: bool,
    pub confirm_quit_while_working: bool,
    pub prevent_idle_sleep: bool,
    pub claude_in_chrome: bool,
    /// Move chats nobody has written in for `auto_archive_days` to Archived.
    pub auto_archive: bool,
    pub auto_archive_days: u32,
    /// Ask the agent to name a chat after its first reply, which costs a request.
    pub smart_titles: bool,
    pub commit_message: CommitMessageSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FirstRunSetupSeen {
    pi: bool,
    deepseek: bool,
}

#[derive(Clone, Debug, Default)]
pub struct CommitMessageSettings {
    pub agent: Option<AgentKind>,
    pub model: Option<String>,
    pub instructions: Option<String>,
}

impl AgentChatSettings {
    pub fn default_permission(&self, kind: AgentKind) -> PermissionMode {
        self.default_permissions
            .iter()
            .find(|(agent, _)| *agent == kind)
            .map_or(PermissionMode::Auto, |(_, mode)| *mode)
    }

    pub fn agents(&self) -> &[AgentKind] {
        &self.agents
    }

    pub fn has_deepseek_api_key(&self) -> bool {
        self.deepseek_api_key.is_some()
            || std::env::var("DEEPSEEK_API_KEY").is_ok_and(|key| !key.trim().is_empty())
    }

    pub fn first_run_setup_seen(&self, kind: AgentKind) -> bool {
        match kind {
            AgentKind::Pi => self.first_run_setup_seen.pi,
            AgentKind::DeepSeek => self.first_run_setup_seen.deepseek,
            AgentKind::Claude | AgentKind::Codex | AgentKind::Opencode => true,
        }
    }

    pub fn mark_first_run_setup_seen(kind: AgentKind, cx: &mut App) {
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            let seen = content
                .agent_chat
                .get_or_insert_default()
                .first_run_setup_seen
                .get_or_insert_default();
            match kind {
                AgentKind::Pi => seen.pi = Some(true),
                AgentKind::DeepSeek => seen.deepseek = Some(true),
                AgentKind::Claude | AgentKind::Codex | AgentKind::Opencode => {}
            }
        });
    }
}

impl Settings for AgentChatSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.agent_chat.clone().unwrap_or_default();
        let permission = content.default_permission.clone().unwrap_or_default();
        let shown = content.agents.clone().unwrap_or_default();
        let mut agents: Vec<AgentKind> = [
            (AgentKind::Claude, shown.claude_code),
            (AgentKind::Codex, shown.codex),
            (AgentKind::Opencode, shown.opencode),
            (AgentKind::DeepSeek, shown.dsh),
            (AgentKind::Pi, shown.pi),
        ]
        .into_iter()
        .filter(|(_, shown)| shown.unwrap_or(true))
        .map(|(kind, _)| kind)
        .collect();
        if agents.is_empty() {
            agents = AgentKind::ALL.to_vec();
        }
        Self {
            enabled: content.enabled.unwrap_or(true),
            dock: content.dock.unwrap_or(DockSide::Left),
            chat_panel_dock: content.chat_panel_dock.unwrap_or(DockSide::Right),
            send_with: content.send_with.unwrap_or_default(),
            compact_transcript: content.compact_transcript.unwrap_or(false),
            inject_repo_map_digest: content.inject_repo_map_digest.unwrap_or(true),
            model_picker: content.model_picker.unwrap_or_default(),
            dictation: content.dictation.unwrap_or(true),
            sound_when_done: content.sound_when_done.unwrap_or(true),
            sound_when_needs_input: content.sound_when_needs_input.unwrap_or(true),
            sound_on_error: content.sound_on_error.unwrap_or(true),
            notifications: content.notifications.unwrap_or(false),
            notify_only_in_background: content.notify_only_in_background.unwrap_or(true),
            auto_compact_tokens: content.auto_compact.unwrap_or(false).then(|| {
                content
                    .auto_compact_limit
                    .unwrap_or(ContextTokens(200_000))
                    .clamped()
            }),
            auto_compact_mode: content.auto_compact_mode.unwrap_or_default(),
            default_effort: effort(content.default_effort.unwrap_or_default()),
            default_permissions: vec![
                (
                    AgentKind::Claude,
                    claude_permission(permission.claude_code.unwrap_or_default()),
                ),
                (
                    AgentKind::Codex,
                    codex_permission(permission.codex.unwrap_or_default()),
                ),
                (
                    AgentKind::Opencode,
                    opencode_permission(permission.opencode.unwrap_or_default()),
                ),
                (
                    AgentKind::DeepSeek,
                    opencode_permission(permission.dsh.unwrap_or_default()),
                ),
                (
                    AgentKind::Pi,
                    opencode_permission(permission.pi.unwrap_or_default()),
                ),
            ],
            agents,
            deepseek_api_key: content
                .deepseek_api_key
                .filter(|api_key| !api_key.trim().is_empty()),
            first_run_setup_seen: {
                let seen = content.first_run_setup_seen.unwrap_or_default();
                FirstRunSetupSeen {
                    pi: seen.pi.unwrap_or(false),
                    deepseek: seen.deepseek.unwrap_or(false),
                }
            },
            steer_while_working: content.while_working.unwrap_or_default()
                == AgentChatWhileWorking::Steer,
            confirm_quit_while_working: content.confirm_quit_while_working.unwrap_or(true),
            prevent_idle_sleep: content.prevent_idle_sleep.unwrap_or(true),
            claude_in_chrome: content.claude_in_chrome.unwrap_or(true),
            auto_archive: content.auto_archive.unwrap_or(true),
            auto_archive_days: content.auto_archive_days.unwrap_or(30).clamp(7, 365),
            smart_titles: content.smart_titles.unwrap_or(false),
            commit_message: {
                let commit_message = content.commit_message.unwrap_or_default();
                CommitMessageSettings {
                    agent: commit_message.agent.and_then(AgentKind::from_setting),
                    model: commit_message
                        .model
                        .filter(|model| !model.trim().is_empty()),
                    instructions: commit_message
                        .instructions
                        .filter(|instructions| !instructions.trim().is_empty()),
                }
            },
        }
    }
}

fn effort(effort: AgentChatDefaultEffort) -> Option<ReasoningLevel> {
    match effort {
        AgentChatDefaultEffort::LastUsed => None,
        AgentChatDefaultEffort::Minimal => Some(ReasoningLevel::Minimal),
        AgentChatDefaultEffort::Low => Some(ReasoningLevel::Low),
        AgentChatDefaultEffort::Medium => Some(ReasoningLevel::Medium),
        AgentChatDefaultEffort::High => Some(ReasoningLevel::High),
        AgentChatDefaultEffort::XHigh => Some(ReasoningLevel::XHigh),
        AgentChatDefaultEffort::Max => Some(ReasoningLevel::Max),
    }
}

fn claude_permission(mode: ClaudeCodePermissionDefault) -> PermissionMode {
    match mode {
        ClaudeCodePermissionDefault::Ask => PermissionMode::Ask,
        ClaudeCodePermissionDefault::AcceptEdits => PermissionMode::AcceptEdits,
        ClaudeCodePermissionDefault::Auto => PermissionMode::Auto,
        ClaudeCodePermissionDefault::DontAsk => PermissionMode::DontAsk,
        ClaudeCodePermissionDefault::Bypass => PermissionMode::FullAccess,
    }
}

fn codex_permission(mode: CodexPermissionDefault) -> PermissionMode {
    match mode {
        CodexPermissionDefault::ReadOnly => PermissionMode::ReadOnly,
        CodexPermissionDefault::Auto => PermissionMode::Auto,
        CodexPermissionDefault::ApproveForMe => PermissionMode::ApproveForMe,
        CodexPermissionDefault::FullAccess => PermissionMode::FullAccess,
    }
}

fn opencode_permission(mode: OpencodePermissionDefault) -> PermissionMode {
    match mode {
        OpencodePermissionDefault::Ask => PermissionMode::Ask,
        OpencodePermissionDefault::AcceptEdits => PermissionMode::AcceptEdits,
        OpencodePermissionDefault::Auto => PermissionMode::Auto,
        OpencodePermissionDefault::FullAccess => PermissionMode::FullAccess,
    }
}

impl AgentKind {
    pub(crate) fn from_setting(agent: AgentChatAgent) -> Option<Self> {
        match agent {
            AgentChatAgent::Automatic => None,
            AgentChatAgent::ClaudeCode => Some(AgentKind::Claude),
            AgentChatAgent::Codex => Some(AgentKind::Codex),
            AgentChatAgent::Opencode => Some(AgentKind::Opencode),
            AgentChatAgent::DeepSeek => Some(AgentKind::DeepSeek),
            AgentChatAgent::Pi => Some(AgentKind::Pi),
        }
    }

    pub(crate) fn to_setting(self) -> AgentChatAgent {
        match self {
            AgentKind::Claude => AgentChatAgent::ClaudeCode,
            AgentKind::Codex => AgentChatAgent::Codex,
            AgentKind::Opencode => AgentChatAgent::Opencode,
            AgentKind::DeepSeek => AgentChatAgent::DeepSeek,
            AgentKind::Pi => AgentChatAgent::Pi,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::settings_content::SettingsContent;

    #[test]
    fn first_run_setup_is_unseen_for_new_installations() {
        let settings = AgentChatSettings::from_settings(&SettingsContent::default());
        assert!(!settings.first_run_setup_seen(AgentKind::Pi));
        assert!(!settings.first_run_setup_seen(AgentKind::DeepSeek));
        assert!(settings.first_run_setup_seen(AgentKind::Claude));
    }

    #[test]
    fn first_run_setup_is_tracked_per_agent() {
        let mut content = SettingsContent::default();
        let seen = content
            .agent_chat
            .get_or_insert_default()
            .first_run_setup_seen
            .get_or_insert_default();
        seen.pi = Some(true);
        let settings = AgentChatSettings::from_settings(&content);
        assert!(settings.first_run_setup_seen(AgentKind::Pi));
        assert!(!settings.first_run_setup_seen(AgentKind::DeepSeek));
    }
}
