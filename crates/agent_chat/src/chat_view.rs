mod attachments;
mod background_tasks;
mod completion;
mod composer;
mod dictation;
mod diff_view;
mod image_viewer;
mod links;
mod mermaid;
mod outline;
mod persistence;
mod queue_panel;
mod search;
mod composer_refs;
mod side_pane;
mod todo_panel;

pub(crate) use composer_refs::{ComposerRefTarget, DiagnosticCitation, SelectionRef};

use crate::{
    AgentChatSettings, AgentKind, MoveChatToPanel, MoveChatToTab, RenameChat, Send, Stop,
    SubmitAnswer,
    chat_style::{
        Chip, accent, flavour_seed, flavour_word, format_elapsed, gradient_spinner, hairline, ink,
        mix, page, text_faint, ui, wash,
    },
    model_picker::{ModelPicker, Selection, agent_icon},
    session::{
        AgentSession, AgentStore, CompareColumn, CompactionContext, Entry, PendingQuestion, Prompt,
        ToolEntry, ToolStatus,
    },
    slash_commands::{
        CommandToken, ContextCommand, ExtensionCommandCall, app_command_for_text,
        context_command_calls, extension_command_calls, replace_context_command_call,
        replace_extension_command_call,
    },
    usage_rings::{ContextCard, UsageCard, context_chip, usage_chip, with_separators},
};
use agent_harness::{DoneStatus, ToolCall, UserInputAnswer, UserInputQuestion, view};

/// Upper bound on generated context injected into the composer, so a large
/// repository cannot stall the editor behind a huge string.
const MAX_CONTEXT_COMMAND_CHARS: usize = 12_000;
use i18n::{t, tc};
use settings::{AgentChatSendKey, Settings as _, SettingsStore};
use gpui::Font;
use theme_settings::ThemeSettings;
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, Bounds, ClipboardItem, ContentMask,
    Context, Entity, EventEmitter, FillOptions, FillRule, FocusHandle, Focusable, FontWeight,
    Hsla, IntoElement, ParentElement, KeyContext, PathBuilder, PathStyle, Pixels, Point, Render,
    ScrollHandle, SharedString, StyleRefinement, Styled, ObjectFit, Subscription, Svg,
    ease_out_quint, Task, TextAlign, TextRun, TextStyleRefinement, Transformation,
    UnderlineStyle, WeakEntity, Window, canvas, div, img, point, px, radians, size, svg,
};
use markdown::{
    CodeBlockRenderer, HeadingLevelStyles, Markdown, MarkdownElement, MarkdownFont, MarkdownOptions,
    MarkdownStyle, TABLE_GROUP, TableActionsFn, parser::CodeBlockKind,
};
use project::Project;
use gpui::{FollowMode, ListAlignment, ListState, list};
#[cfg(test)]
use gpui::ListOffset;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    {sync::Arc, time::Duration},
};
use theme::ActiveTheme as _;
use util::ResultExt as _;
use ui::{
    CommonAnimationExt as _, ContextMenu, ContextMenuEntry, Icon, IconName, IconSize, Label,
    PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*,
};
use std::time::Instant;
use gpui::ExternalPaths;
use workspace::{
    DraggedSelection, Toast, Workspace,
    item::{Item, ItemEvent, TabContentParams},
    notifications::NotificationId,
};
use wu_actions::{OpenSettingsAt, OpenSettingsPage};

const CONTENT_WIDTH: f32 = 736.;
const COMPOSER_WIDTH: f32 = CONTENT_WIDTH + 32.;
const SIDE_GUTTER: f32 = 48.;
const LIST_OVERDRAW: f32 = 1200.;
const SCROLL_BUTTON_THRESHOLD: f32 = 320.;
const AT_BOTTOM: f32 = 2.;
const COMPOSER_RADIUS: f32 = 26.;
const DOCKED_COMPOSER_RADIUS: f32 = 22.;
const SEND_BUTTON_SIZE: f32 = 28.;
const USER_COLLAPSED_LINES: usize = 5;
const USER_COLLAPSE_CHARS: usize = 400;
const USER_LINE_HEIGHT: f32 = 22.;
const USER_TOGGLE_GAP: f32 = 8.;
const ATTACHMENT_THUMB_WIDTH: f32 = 112.;
const ATTACHMENT_THUMB_HEIGHT: f32 = 80.;
const GENERATED_IMAGE_MAX_WIDTH: f32 = 512.;
const GENERATED_IMAGE_MAX_HEIGHT: f32 = 420.;
const SPACE_SM: f32 = 8.;
const SPACE_MD: f32 = 12.;
const SPACE_LG: f32 = 16.;
const FIRST_ROW_BREATHING_ROOM: f32 = 10.;
const TRANSCRIPT_BOTTOM_PAD: f32 = 32.;
const MD_BLOCK_GAP: f32 = 12.;
const TREE_ROW_HEIGHT: f32 = 32.;
const TREE_GUTTER: f32 = 48.;
const TREE_TRUNK_X: f32 = 12.5;
const TREE_BEND_RADIUS: f32 = 6.;
const TREE_BRANCH_END_X: f32 = 28.;
const TREE_ICON_LEFT: f32 = 32.;
const TREE_ICON_SIZE: f32 = 16.;
const TREE_TEXT_GAP: f32 = 8.;
const CHIP_HEIGHT: f32 = 38.;
const CHIP_CARD_HEIGHT: f32 = 30.;
const CHIP_HEADER_HEIGHT: f32 = CHIP_CARD_HEIGHT - 2.;
const CHIPS_TOP_PAD: f32 = 2.;
const TOOL_GROUP_HEADER_HEIGHT: f32 = 26.;
const GROUP_CHEVRON_WIDTH: f32 = 22.;
const GROUP_HEADER_GAP: f32 = 6.;
const TOOL_TEXT_SIZE: f32 = 12.;
const THOUGHT_BODY_SIZE: f32 = 15.;
const THOUGHT_CODE_SIZE: f32 = 14.;
const TOOL_LINE_HEIGHT: f32 = 18.;
const TOOL_SHIMMER_HALF_WIDTH: f32 = 0.36;
const TOOL_SHIMMER_STRIP_WIDTH: f32 = 2.;
const DETAIL_SEPARATOR: f32 = 1.;
const BLOB_AFFORDANCE_HEIGHT: f32 = 24.;
const CALL_WRAP_COLUMNS: usize = 80;
const OUTPUT_MAX_LINES: usize = 24;
const OUTPUT_LINE_HEIGHT: f32 = 18.;
const CODE_HEADER_HEIGHT: f32 = 28.;
const CODE_ACTION_SIZE: f32 = 22.;
const DIAGRAM_MAX_HEIGHT: f32 = 480.;
const SUBAGENT_SPINNER_CELL: f32 = 2.;
const SUBAGENT_SPINNER_DIM: f32 = 0.1;
const SUBAGENT_SPINNER_PERIOD: Duration = Duration::from_millis(750);
const COPIED_FEEDBACK: Duration = Duration::from_millis(1200);
const DOWNLOADED_FEEDBACK: Duration = Duration::from_secs(3);
const REVEALED_HIGHLIGHT: Duration = Duration::from_secs(2);
const AUTO_ADVANCE: Duration = Duration::from_millis(220);
const FIRST_RUN_SETUP_DOCS_URL: &str = "https://github.com/Fenghu146/wuIDE/blob/main/FORK.md";
const USAGE_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const GROUP_SHIMMER: Duration = Duration::from_millis(3400);
const FADE_IN: Duration = Duration::from_millis(260);
const GLIDE: Duration = Duration::from_millis(280);
const GLIDE_FRAME: Duration = Duration::from_millis(16);

#[derive(Clone)]
struct SubagentRef {
    id: String,
    title: SharedString,
}

pub struct ChatView {
    session: Entity<AgentSession>,
    subagent: Option<SubagentRef>,
    host: Option<WeakEntity<ChatView>>,
    docked: bool,
    side_pane: Option<side_pane::SidePane>,
    side_pane_openings: usize,
    _side_pane_load: Task<()>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    store: Entity<AgentStore>,
    project: Entity<Project>,
    composer: Entity<Editor>,
    list: ListState,
    turns: Vec<Turn>,
    compare_lists: HashMap<String, ListState>,
    compare_turns: HashMap<String, Vec<Turn>>,
    compare_selection: Rc<RefCell<Vec<AgentKind>>>,
    compare_menu: PopoverMenuHandle<ContextMenu>,
    show_scroll_button: bool,
    expanded_rows: HashSet<String>,
    group_overrides: HashMap<String, bool>,
    expanded_users: HashSet<usize>,
    expanded_questions: HashSet<String>,
    user_markdown: HashMap<usize, Entity<Markdown>>,
    selected_options: HashMap<String, Vec<String>>,
    question_pages: HashMap<String, usize>,
    answer_editors: HashMap<String, (Entity<Editor>, Subscription)>,
    question_focus: FocusHandle,
    command_menu: Option<completion::CompletionMenu>,
    mention_results: Vec<completion::MentionItem>,
    _mention_search: Task<()>,
    composer_skills: Vec<agent_harness::SkillRef>,
    composer_refs: Vec<composer_refs::ComposerRef>,
    next_composer_ref_id: u64,
    /// A chat offers its digest only once, even when the chip is removed.
    digest_offered: bool,
    _digest_chip: Task<()>,
    attachments: Vec<std::path::PathBuf>,
    lightbox: Option<image_viewer::Lightbox>,
    generated_image_layouts: std::cell::RefCell<HashMap<std::path::PathBuf, Option<(Pixels, f32)>>>,
    diff_cache: std::cell::RefCell<HashMap<String, Arc<diff_view::FileDiffView>>>,
    diff_tasks: std::cell::RefCell<Vec<Task<()>>>,
    full_output: HashSet<String>,
    dictation: dictation::DictationState,
    dictation_model_ready: std::cell::Cell<Option<bool>>,
    _dictation_levels: Task<()>,
    _dictation_events: Task<()>,
    _dictation_download: Task<()>,
    _glide: Task<()>,
    container_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    root_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    painted_turns: Rc<std::cell::RefCell<HashMap<usize, Bounds<Pixels>>>>,
    this: WeakEntity<ChatView>,
    rename_editor: Option<Entity<Editor>>,
    _rename_subscription: Option<Subscription>,
    background_ticking: bool,
    _background_tick: Task<()>,
    search: search::SearchState,
    outline_hover: Option<usize>,
    timeline_hover: Option<usize>,
    timeline_selection: Option<usize>,
    expanded_work: HashSet<usize>,
    todo_panel: todo_panel::TodoPanelState,
    known_paths: HashMap<std::path::PathBuf, links::PathState>,
    scanned_sources: HashMap<gpui::EntityId, usize>,
    link_menu: Option<links::LinkMenu>,
    diagrams: std::cell::RefCell<HashMap<(String, bool), mermaid::Diagram>>,
    diagram_tasks: HashMap<(String, bool), Task<()>>,
    diagram_scan: (Option<bool>, HashMap<gpui::EntityId, usize>),
    diagram_sources_shown: HashSet<String>,
    editing_queued: Option<queue_panel::QueuedEdit>,
    lightbox_focus: FocusHandle,
    attachment_error: Option<SharedString>,
    staging_count: usize,
    dismissed_command: Option<CommandToken>,
    command_scroll: ScrollHandle,
    model_picker: PopoverMenuHandle<ModelPicker>,
    copied: Option<SharedString>,
    revealed_turn: Option<usize>,
    flavour_seed: u64,
    _extension_commands: Task<()>,
    /// In-flight generation for a /conventions or /repo-map expansion.
    _context_command: Task<()>,
    _copied_reset: Task<()>,
    _revealed_reset: Task<()>,
    _auto_advance: Task<()>,
    _poll_usage: Task<()>,
    first_run_setup_prompt: Option<AgentKind>,
    _first_run_setup_check: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        session: Entity<AgentSession>,
        store: Entity<AgentStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(session, None, store, project, workspace, window, cx)
    }

    fn build(
        session: Entity<AgentSession>,
        subagent: Option<SubagentRef>,
        store: Entity<AgentStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = session.read(cx).kind();
        let flavour = flavour_seed(&session.read(cx).metadata().id);
        let composer = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 10, window, cx);
            editor.set_placeholder_text(&t!("Ask the agent. @ for files, / for commands"), window, cx);
            editor.set_bar_cursor_width(px(1.), cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(ui(14.).into()),
                line_height: Some(ui(22.75).into()),
                ..Default::default()
            });
            editor
        });
        store.update(cx, |store, cx| {
            let cwd = session.read(cx).metadata().cwd.clone();
            store.ensure_models(kind, Some(cwd), cx);
            store.refresh_plan_usage(kind, false, cx);
        });
        let markdown = store.read(cx).languages().language_for_name("Markdown");
        cx.spawn({
            let composer = composer.clone();
            async move |_, cx| {
                let Some(markdown) = markdown.await.log_err() else {
                    return;
                };
                composer.update(cx, |editor, cx| {
                    if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                        buffer.update(cx, |buffer, cx| buffer.set_language(Some(markdown), cx));
                    }
                });
            }
        })
        .detach();
        let poll_usage = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(USAGE_POLL_INTERVAL).await;
                let refreshed = this.update(cx, |this, cx| {
                    this.store
                        .update(cx, |store, cx| store.refresh_plan_usage(kind, false, cx))
                });
                if refreshed.is_err() {
                    return;
                }
            }
        });
        let list = ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW));
        list.set_follow_mode(FollowMode::Tail);
        let subscriptions = vec![
            cx.observe_in(&session, window, |this, session, window, cx| {
                if session.read(cx).is_deleted() {
                    cx.emit(ItemEvent::CloseItem);
                    return;
                }
                this.sync_turns(cx);
                if !this.search.is_empty() {
                    cx.emit(workspace::searchable::SearchEvent::MatchesInvalidated);
                }
                if this.subagent.is_none() {
                    this.sync_answer_editors(window, cx);
                }
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }),
            cx.subscribe(&composer, |this, _, event: &EditorEvent, cx| match event {
                EditorEvent::BufferEdited => {
                    this.update_command_menu(cx);
                    cx.notify();
                }
                EditorEvent::SelectionsChanged { .. } => this.update_command_menu(cx),
                _ => {}
            }),
            cx.on_release(|this, cx| this.clear_search_highlights(cx)),
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
            cx.observe(&store, |this, _, cx| {
                if this.subagent.is_none() {
                    this.pin_default_settings(cx);
                }
                cx.notify();
            }),
            cx.observe_global::<SettingsStore>(|this, cx| {
                if this.first_run_setup_prompt == Some(AgentKind::DeepSeek)
                    && AgentChatSettings::get_global(cx).has_deepseek_api_key()
                {
                    this.first_run_setup_prompt = None;
                    cx.notify();
                }
            }),
        ];
        let mut view = Self {
            session,
            subagent,
            host: None,
            docked: false,
            side_pane: None,
            side_pane_openings: 0,
            _side_pane_load: Task::ready(()),
            workspace,
            focus_handle: cx.focus_handle(),
            store,
            project,
            composer,
            list,
            turns: Vec::new(),
            compare_lists: HashMap::default(),
            compare_turns: HashMap::default(),
            compare_selection: Rc::new(RefCell::new(Vec::new())),
            compare_menu: PopoverMenuHandle::default(),
            show_scroll_button: false,
            expanded_rows: HashSet::default(),
            group_overrides: HashMap::default(),
            expanded_users: HashSet::default(),
            expanded_questions: HashSet::default(),
            user_markdown: HashMap::default(),
            selected_options: HashMap::default(),
            question_pages: HashMap::default(),
            answer_editors: HashMap::default(),
            question_focus: cx.focus_handle(),
            command_menu: None,
            mention_results: Vec::new(),
            _mention_search: Task::ready(()),
            composer_skills: Vec::new(),
            composer_refs: Vec::new(),
            next_composer_ref_id: 0,
            digest_offered: false,
            _digest_chip: Task::ready(()),
            attachments: Vec::new(),
            lightbox: None,
            generated_image_layouts: Default::default(),
            diff_cache: Default::default(),
            diff_tasks: Default::default(),
            full_output: HashSet::default(),
            dictation: dictation::DictationState::Idle,
            dictation_model_ready: Default::default(),
            _dictation_levels: Task::ready(()),
            _dictation_events: Task::ready(()),
            _dictation_download: Task::ready(()),
            _glide: Task::ready(()),
            container_bounds: Default::default(),
            root_bounds: Default::default(),
            painted_turns: Default::default(),
            this: cx.entity().downgrade(),
            rename_editor: None,
            _rename_subscription: None,
            background_ticking: false,
            _background_tick: Task::ready(()),
            search: Default::default(),
            outline_hover: None,
            timeline_hover: None,
            timeline_selection: None,
            expanded_work: HashSet::default(),
            todo_panel: Default::default(),
            known_paths: HashMap::default(),
            scanned_sources: HashMap::default(),
            link_menu: None,
            diagrams: Default::default(),
            diagram_tasks: HashMap::default(),
            diagram_scan: Default::default(),
            diagram_sources_shown: HashSet::default(),
            editing_queued: None,
            lightbox_focus: cx.focus_handle(),
            attachment_error: None,
            staging_count: 0,
            dismissed_command: None,
            command_scroll: ScrollHandle::new(),
            model_picker: PopoverMenuHandle::default(),
            copied: None,
            revealed_turn: None,
            flavour_seed: flavour,
            _extension_commands: Task::ready(()),
            _context_command: Task::ready(()),
            _copied_reset: Task::ready(()),
            _revealed_reset: Task::ready(()),
            _auto_advance: Task::ready(()),
            _poll_usage: poll_usage,
            first_run_setup_prompt: None,
            _first_run_setup_check: Task::ready(()),
            _subscriptions: subscriptions,
        };
        view.pin_default_settings(cx);
        view.sync_answer_editors(window, cx);
        view.sync_turns(cx);
        view.offer_repo_digest(window, cx);
        view.check_first_run_setup(cx);
        view
    }

    fn check_first_run_setup(&mut self, cx: &mut Context<Self>) {
        let kind = self.session.read(cx).kind();
        let settings = AgentChatSettings::get_global(cx);
        if !matches!(kind, AgentKind::Pi | AgentKind::DeepSeek)
            || settings.first_run_setup_seen(kind)
        {
            return;
        }
        if kind == AgentKind::DeepSeek {
            if !settings.has_deepseek_api_key() {
                self.first_run_setup_prompt = Some(kind);
                cx.notify();
            }
            return;
        }
        self._first_run_setup_check = cx.spawn(async move |this, cx| {
            let has_credentials = cx
                .background_spawn(async { agent_harness::acp::pi_has_usable_credentials() })
                .await;
            this.update(cx, |this, cx| {
                if !has_credentials {
                    this.first_run_setup_prompt = Some(AgentKind::Pi);
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn dismiss_first_run_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(kind) = self.first_run_setup_prompt.take() {
            AgentChatSettings::mark_first_run_setup_seen(kind, cx);
            cx.notify();
        }
    }

    fn import_pi_from_global(&mut self, cx: &mut Context<Self>) {
        self.dismiss_first_run_setup(cx);
        let workspace = self.workspace.clone();
        let refresh = cx.background_spawn(async { agent_harness::acp::resync_pi_from_global() });
        cx.spawn(async move |_, cx| {
            let message = match refresh.await {
                Ok(count) => t!("Imported {count} Pi configuration files", count = count).to_string(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => t!(
                    "No global Pi configuration found; sign in with Pi or use cc-switch first"
                )
                .to_string(),
                Err(error) => {
                    log::warn!("failed to import Pi configuration: {error}");
                    t!("Could not import Pi configuration; see the log for details").to_string()
                }
            };
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<ChatView>(), message).autohide(),
                        cx,
                    )
                })
                .log_err();
        })
        .detach();
    }

    fn render_first_run_setup_prompt(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let kind = self.first_run_setup_prompt?;
        let colors = cx.theme().colors();
        let name = kind.label();
        let primary_action = match kind {
            AgentKind::Pi => Some(
                Button::new("first-run-import-pi", t!("Import from global Pi config"))
                    .on_click(cx.listener(|this, _, _, cx| this.import_pi_from_global(cx)))
                    .into_any_element(),
            ),
            AgentKind::DeepSeek => Some(
                Button::new("first-run-deepseek-key", t!("Enter DeepSeek API key"))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.dispatch_action(
                            Box::new(OpenSettingsAt {
                                path: "agent_chat.deepseek_api_key".to_owned(),
                                target: None,
                            }),
                            cx,
                        );
                        this.dismiss_first_run_setup(cx);
                    }))
                    .into_any_element(),
            ),
            AgentKind::Claude | AgentKind::Codex | AgentKind::Opencode => None,
        };
        Some(
            div()
                .id("agent-first-run-setup")
                .w_full()
                .mb(px(6.))
                .p(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.elevated_surface_background)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("{name} needs credentials", name = name)),
                )
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(t!(
                            "{name} runs with a private HOME, so it cannot see credentials from your global config until you import them or enter a key here.",
                            name = name
                        )),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .flex_wrap()
                        .children(primary_action)
                        .child(
                            Button::new("first-run-open-settings", t!("Open Agent Chat settings"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    window.dispatch_action(
                                        Box::new(OpenSettingsPage {
                                            page: "Agent Chat".to_owned(),
                                            target: None,
                                        }),
                                        cx,
                                    );
                                    this.dismiss_first_run_setup(cx);
                                })),
                        )
                        .child(
                            Button::new("first-run-docs", t!("Read setup docs")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    cx.open_url(FIRST_RUN_SETUP_DOCS_URL);
                                    this.dismiss_first_run_setup(cx);
                                }),
                            ),
                        )
                        .child(
                            Button::new("first-run-dismiss", t!("Dismiss")).on_click(
                                cx.listener(|this, _, _, cx| this.dismiss_first_run_setup(cx)),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn sync_answer_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        self.expanded_questions.retain(|id| {
            session
                .pending_questions()
                .iter()
                .flat_map(|pending| &pending.questions)
                .any(|question| &question.id == id)
        });
        let focus_was_in_question = self.question_focus.is_focused(window)
            || self
                .answer_editors
                .values()
                .any(|(editor, _)| editor.focus_handle(cx).is_focused(window));
        let has_question = !session.pending_questions().is_empty();
        let free_text: Vec<(String, bool, bool)> = session
            .pending_questions()
            .iter()
            .filter(|pending| !pending.is_permission())
            .flat_map(|pending| &pending.questions)
            .filter(|question| question.options.is_empty() || question.accepts_typed_answer)
            .map(|question| {
                (
                    question.id.clone(),
                    question.options.is_empty(),
                    question.multi_select,
                )
            })
            .collect();
        self.answer_editors.retain(|question_id, _| {
            free_text.iter().any(|(id, _, _)| id == question_id)
        });
        if has_question && self.composer.focus_handle(cx).is_focused(window) {
            window.focus(&self.question_focus, cx);
        } else if !has_question && focus_was_in_question {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
        for (question_id, standalone, multi_select) in free_text {
            if self.answer_editors.contains_key(&question_id) {
                continue;
            }
            let editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(1, 6, window, cx);
                let (placeholder, font_size, line_height) = if standalone {
                    (t!("Type your answer…"), 14., 22.75)
                } else {
                    (t!("Something else"), 13.5, 20.)
                };
                editor.set_placeholder_text(&placeholder, window, cx);
                editor.set_text_style_refinement(TextStyleRefinement {
                    font_size: Some(ui(font_size).into()),
                    line_height: Some(ui(line_height).into()),
                    ..Default::default()
                });
                editor
            });
            let subscription = cx.subscribe(&editor, {
                let question_id = question_id.clone();
                move |this, editor, event: &EditorEvent, cx| {
                    if !matches!(event, EditorEvent::BufferEdited) {
                        return;
                    }
                    if !multi_select && !editor.read(cx).text(cx).trim().is_empty() {
                        this.selected_options.remove(&question_id);
                        this._auto_advance = Task::ready(());
                    }
                    cx.notify();
                }
            });
            self.answer_editors
                .insert(question_id, (editor, subscription));
        }
    }

    fn answer_labels(&self, question: &UserInputQuestion, cx: &App) -> Vec<String> {
        let mut labels = self
            .selected_options
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        if (labels.is_empty() || question.multi_select)
            && let Some((editor, _)) = self.answer_editors.get(&question.id)
        {
            let text = editor.read(cx).text(cx).trim().to_string();
            if !text.is_empty() {
                labels.push(text);
            }
        }
        labels
    }

    fn pin_default_settings(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let Some(models) = self.store.read(cx).models_discovered(session.kind()) else {
            return;
        };
        if session.settings().model.is_some() {
            if let Some(reasoning) = crate::session::reasoning_for_model(session.settings(), models)
            {
                self.session.update(cx, |session, cx| {
                    session.pin_settings(|settings| settings.reasoning = reasoning, cx)
                });
            }
            return;
        }
        let Some(model) = view::default_model(models).cloned() else {
            return;
        };
        self.session.update(cx, |session, cx| {
            session.pin_settings(
                |settings| {
                    settings.reasoning =
                        view::clamp_reasoning(settings.reasoning, &model.reasoning_levels);
                    settings.model = Some(model.id.clone());
                },
                cx,
            )
        });
    }

    pub fn session(&self) -> &Entity<AgentSession> {
        &self.session
    }

    pub fn is_subagent(&self) -> bool {
        self.subagent.is_some()
    }

    pub(crate) fn is_docked(&self) -> bool {
        self.docked
    }

    pub(crate) fn set_docked(
        &mut self,
        docked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.docked = docked;
        if docked {
            self.close_side_pane(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn move_to_panel(
        &mut self,
        _: &MoveChatToPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subagent.is_some() || self.docked {
            cx.propagate();
            return;
        }
        let Some(view) = self.this.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chat_panel::move_chat_to_panel(workspace, view, window, cx)
                })
                .log_err();
        });
    }

    pub(crate) fn move_to_tab(
        &mut self,
        _: &MoveChatToTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.docked {
            cx.propagate();
            return;
        }
        let Some(view) = self.this.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chat_panel::move_chat_to_tab(workspace, view, window, cx)
                })
                .log_err();
        });
    }

    fn entries<'a>(&self, cx: &'a App) -> &'a [Entry] {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session
                .subagent(&subagent.id)
                .map_or(&[], |subagent| subagent.entries()),
            None => session.entries(),
        }
    }

    fn is_working(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session.subagent_running(&subagent.id),
            None => session.is_working(),
        }
    }

    fn working_since(&self, cx: &App) -> Option<Instant> {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session
                .subagent_running(&subagent.id)
                .then(|| session.subagent(&subagent.id).map(|subagent| subagent.started_at()))
                .flatten(),
            None => session.working_since(),
        }
    }

    fn open_subagent(
        &mut self,
        id: String,
        call: &ToolCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subagent = SubagentRef {
            id,
            title: subagent_title(call),
        };
        match self.host.as_ref().and_then(|host| host.upgrade()) {
            Some(host) => host.update(cx, |host, cx| {
                host.open_subagent_in_side_pane(subagent, window, cx)
            }),
            None => self.open_subagent_in_side_pane(subagent, window, cx),
        }
    }

    fn open_subagent_in_tab(
        &mut self,
        subagent: SubagentRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();
        let store = self.store.clone();
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let existing = workspace.items_of_type::<ChatView>(cx).find(|view| {
                        let view = view.read(cx);
                        view.session == session
                            && view.subagent.as_ref().map(|open| &open.id) == Some(&subagent.id)
                    });
                    if let Some(view) = existing {
                        workspace.activate_item(&view, true, true, window, cx);
                        return;
                    }
                    let weak_workspace = cx.entity().downgrade();
                    let view = cx.new(|cx| {
                        ChatView::build(
                            session,
                            Some(subagent),
                            store,
                            project,
                            weak_workspace,
                            window,
                            cx,
                        )
                    });
                    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                })
                .log_err();
        });
    }

    fn rename_chat(&mut self, _: &RenameChat, window: &mut Window, cx: &mut Context<Self>) {
        if self.subagent.is_some() || self.rename_editor.is_some() {
            return;
        }
        let title = self.title(cx);
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(title, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    // Opening from a double-click briefly moves focus, so wait for it to settle.
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let current = this.rename_editor.as_ref() == Some(&editor);
                        if current && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_renaming(true, window, cx);
                        }
                    });
                }
            }
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.rename_editor = Some(editor);
        self._rename_subscription = Some(subscription);
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    fn finish_renaming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.rename_editor.take() else {
            return;
        };
        self._rename_subscription = None;
        if save {
            let text = editor.read(cx).text(cx);
            let id = self.session.read(cx).metadata().id.clone();
            self.store
                .update(cx, |store, cx| store.rename_session(&id, text, cx));
        }
        if editor.focus_handle(cx).is_focused(window) {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    pub(crate) fn title(&self, cx: &App) -> SharedString {
        if let Some(subagent) = &self.subagent {
            return subagent.title.clone();
        }
        crate::session::display_title(&self.session.read(cx).metadata().title)
    }

    pub(super) fn active_open_files(&self, cx: &App) -> Vec<String> {
        self.project
            .read(cx)
            .opened_buffers(cx)
            .iter()
            .filter_map(|buffer| {
                buffer
                    .read(cx)
                    .file()
                    .map(|file| file.path().to_string())
            })
            .take(40)
            .collect()
    }

    /// Context the agent cannot rebuild from its transcript: the files the user
    /// has open, the task being worked on and the current diagnostic count.
    fn compaction_context(&self, cx: &App) -> CompactionContext {
        let session = self.session.read(cx);
        let task = session
            .entries()
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::User { text, .. } if !text.trim().is_empty() => Some(text.to_string()),
                _ => None,
            })
            .or_else(|| {
                let title = session.metadata().title.as_str();
                (!title.is_empty()).then(|| title.to_string())
            });
        let branch = session.metadata().branch.clone();
        let project = self.project.read(cx);
        let diagnostics = project.diagnostic_summary(false, cx);
        CompactionContext {
            active_files: self.active_open_files(cx),
            task,
            diagnostics: Some(diagnostics.error_count + diagnostics.warning_count),
            repo_digest: None,
            branch,
        }
    }

    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text(cx);
        if self.session.read(cx).is_deleted() || self.staging_count > 0 {
            return;
        }
        if text.trim().is_empty() && self.attachments.is_empty() {
            if self.editing_queued.is_some() {
                self.cancel_queued_edit(window, cx);
            } else {
                self.steer_newest_queued(cx);
            }
            return;
        }
        self.composer
            .update(cx, |editor, cx| editor.clear(window, cx));
        if self.attachments.is_empty()
            && self.editing_queued.is_none()
            && let Some(command) = app_command_for_text(&text, &self.command_items(cx))
        {
            self.run_app_command(command, window, cx);
            return;
        }
        if self.attachments.is_empty()
            && self.editing_queued.is_none()
            && self.expand_context_commands(text.clone(), window, cx)
        {
            return;
        }
        if self.attachments.is_empty()
            && self.editing_queued.is_none()
            && self.redirect_hidden_command(&text, window, cx)
        {
            return;
        }
        if self.attachments.is_empty()
            && self.editing_queued.is_none()
            && self.expand_extension_commands(text.clone(), window, cx)
        {
            return;
        }
        let skills = std::mem::take(&mut self.composer_skills)
            .into_iter()
            .filter(|skill| text.contains(&format!("${}", skill.name)))
            .collect();
        let title_hint = Some(text.clone());
        let text = self.expand_composer_refs(&text, cx);
        let prompt = Prompt {
            text,
            attachments: std::mem::take(&mut self.attachments),
            skills,
            title_hint,
        };
        self.attachment_error = None;
        if self.editing_queued.is_some() {
            self.save_queued_edit(prompt, window, cx);
            return;
        }
        let mut context = self.compaction_context(cx);
        context.task = prompt
            .title_hint
            .clone()
            .or_else(|| (!prompt.text.trim().is_empty()).then(|| prompt.text.clone()));
        self.session.update(cx, |session, cx| {
            session.set_compaction_context(context);
            session.send_message(prompt, cx);
        });
        self.glide_to_bottom(cx);
    }

    /// Runs extension-provided slash commands found in `text`, replacing each
    /// command line with its output and sending the expanded message once every
    /// command has run. Returns `true` when such a command was found, in which
    /// case the caller must not continue with the regular send.
    fn expand_extension_commands(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let extension_commands = completion::extension_slash_commands(cx);
        let calls = extension_command_calls(&text, &extension_commands);
        if calls.is_empty() {
            return false;
        }
        for call in &calls {
            let Some(command) = extension_commands.iter().find(|command| {
                command.extension_id == call.extension_id && command.name == call.name
            }) else {
                continue;
            };
            if command.requires_argument && call.arguments.is_empty() {
                let message = t!("/{name} requires an argument.", name = command.name.as_ref())
                    .to_string();
                self.restore_failed_extension_send(text, Some(message), window, cx);
                return true;
            }
        }

        let store = extension_host::ExtensionStore::try_global(cx);
        let mut resolved: Vec<(ExtensionCommandCall, bool, Arc<dyn extension::Extension>)> =
            Vec::new();
        for call in calls {
            // Commands can only come from the extension store, so a missing
            // store or instance means the extension was uninstalled in between.
            let extension = store
                .as_ref()
                .and_then(|store| store.read(cx).wasm_extension_for_id(&call.extension_id));
            let Some(extension) = extension else {
                let message = t!(
                    "The extension providing /{name} is not installed.",
                    name = call.name.as_ref()
                )
                .to_string();
                self.restore_failed_extension_send(text, Some(message), window, cx);
                return true;
            };
            let requires_argument = extension_commands
                .iter()
                .find(|command| {
                    command.extension_id == call.extension_id && command.name == call.name
                })
                .is_some_and(|command| command.requires_argument);
            resolved.push((call, requires_argument, extension));
        }

        let skills = std::mem::take(&mut self.composer_skills)
            .into_iter()
            .filter(|skill| text.contains(&format!("${}", skill.name)))
            .collect::<Vec<_>>();
        let attachments = std::mem::take(&mut self.attachments);
        self._extension_commands = cx.spawn_in(window, async move |this, cx| {
            let mut expanded_text = text.clone();
            let mut failure: Option<String> = None;
            for (call, requires_argument, extension) in resolved.into_iter().rev() {
                let command = extension::SlashCommand {
                    name: call.name.to_string(),
                    description: String::new(),
                    tooltip_text: String::new(),
                    requires_argument,
                };
                match extension.run_slash_command(command, call.arguments.clone(), None).await {
                    Ok(output) => {
                        expanded_text =
                            replace_extension_command_call(&expanded_text, &call, &output.text);
                    }
                    Err(error) => {
                        failure = Some(
                            t!(
                                "Failed to run /{name}: {error}",
                                name = call.name.as_ref(),
                                error = error.to_string()
                            )
                            .to_string(),
                        );
                        break;
                    }
                }
            }
            this.update_in(cx, |this, window, cx| {
                if let Some(message) = failure {
                    this.composer_skills = skills;
                    this.attachments = attachments;
                    this.restore_failed_extension_send(text, Some(message), window, cx);
                    return;
                }
                this.attachment_error = None;
                let prompt = Prompt {
                    text: expanded_text,
                    attachments,
                    skills,
                    title_hint: None,
                };
                this.session
                    .update(cx, |session, cx| session.send_message(prompt, cx));
                this.glide_to_bottom(cx);
            })
            .ok();
        });
        true
    }

    /// Puts `text` back into the composer after an extension command could not
    /// be run, optionally showing `message` as a toast.
    fn restore_failed_extension_send(
        &mut self,
        text: String,
        message: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer
            .update(cx, |editor, cx| editor.set_text(text.as_str(), window, cx));
        if let Some(message) = message {
            self.workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<ChatView>(), message).autohide(),
                        cx,
                    )
                })
                .log_err();
        }
    }

    /// Generates the content of a context command (conventions or repo map)
    /// and puts it in the composer, appending to whatever the user already
    /// typed. Nothing is ever sent automatically: the user reads the injection
    /// before it goes out.
    fn insert_context(
        &mut self,
        command: ContextCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer.read(cx).text(cx);
        self.fill_context_command(command, text, window, cx);
    }

    /// Expands every context command line in `text` in place and leaves the
    /// result in the composer. Returns `true` when such a command was found, in
    /// which case the caller must not send the message.
    fn expand_context_commands(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let calls = context_command_calls(&text);
        if calls.is_empty() {
            return false;
        }
        // One command per message is the common case; handle the first and keep
        // the rest literal so a malformed message cannot spawn many builds.
        let call = &calls[0];
        self.fill_context_command(call.command, text, window, cx);
        true
    }

    fn fill_context_command(
        &mut self,
        command: ContextCommand,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The content task is created here, where `&App` is available, so the
        // async part only has to move strings around.
        let content_task: Task<Option<String>> = match command {
            ContextCommand::Conventions => {
                let roots = self
                    .project
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .collect::<Vec<_>>();
                let docs = repo_wiki::conventions::conventions_task(roots, cx);
                cx.background_spawn(async move {
                    repo_wiki::conventions::conventions_markdown(&docs.await)
                })
            }
            ContextCommand::RepoMap => {
                let map = repo_wiki::symbol_map::symbol_map_task(self.project.clone(), cx);
                cx.background_spawn(async move {
                    Some(map.await.to_markdown(MAX_CONTEXT_COMMAND_CHARS))
                })
            }
        };
        let workspace = self.workspace.clone();

        self._context_command = cx.spawn_in(window, async move |this, cx| {
            let Some(content) = content_task.await else {
                let message = t!(
                    "No project conventions found. Create an AGENTS.md at the project root, or use the repo map panel to add one."
                )
                .to_string();
                workspace
                    .update_in(cx, |workspace, _window, cx| {
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<ChatView>(), message).autohide(),
                            cx,
                        )
                    })
                    .log_err();
                return;
            };

            let expanded = match context_command_calls(&text)
                .into_iter()
                .find(|call| call.command == command)
            {
                Some(call) => replace_context_command_call(&text, &call, &content),
                // Completed from the slash menu rather than typed: append
                // instead of replacing a line that is not there.
                None if text.trim().is_empty() => content,
                None => format!("{text}

{content}"),
            };

            this.update_in(cx, |this, window, cx| {
                this.composer.update(cx, |editor, cx| {
                    editor.set_text(expanded.as_str(), window, cx);
                });
            })
            .log_err();
        });
    }

    fn glide_to_bottom(&mut self, cx: &mut Context<Self>) {
        let start = self.scroll_top();
        self._glide = cx.spawn(async move |this, cx| {
            let frames = (GLIDE.as_millis() / GLIDE_FRAME.as_millis()).max(1) as u32;
            for frame in 1..=frames {
                cx.background_executor().timer(GLIDE_FRAME).await;
                let progress = ease_out_quint()(frame as f32 / frames as f32);
                let still_open = this.update(cx, |this, cx| {
                    let target = this.list.max_offset_for_scrollbar().y;
                    let y = start + (target - start) * progress;
                    this.list.set_offset_from_scrollbar(point(px(0.), -y));
                    cx.notify();
                });
                if still_open.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.list.set_follow_mode(FollowMode::Tail);
                cx.notify();
            })
            .ok();
        });
    }

    fn steer_newest_queued(&mut self, cx: &mut Context<Self>) {
        let newest = self.session.read(cx).queue().last().map(|queued| queued.id);
        if let Some(id) = newest {
            self.session
                .update(cx, |session, cx| session.steer_queued(id, cx));
        }
    }

    fn stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| session.stop(cx));
    }

    // A tail-following list reports its anchor past the end, so clamp to the real maximum.
    fn scroll_top(&self) -> Pixels {
        (-self.list.scroll_px_offset_for_scrollbar().y).min(self.list.max_offset_for_scrollbar().y)
    }

    fn update_scroll_state(&mut self) {
        let distance = if self.list.is_following_tail() {
            0.
        } else {
            f32::from(self.list.max_offset_for_scrollbar().y - self.scroll_top()).max(0.)
        };
        if distance > SCROLL_BUTTON_THRESHOLD {
            self.show_scroll_button = true;
        } else if distance <= AT_BOTTOM {
            self.show_scroll_button = false;
        }
    }

    fn copy(&mut self, key: SharedString, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_done(key, COPIED_FEEDBACK, cx);
    }

    /// Scrolls to a saved message, looking it up by its text if the chat has changed since.
    pub(crate) fn reveal_message(
        &mut self,
        entry: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_turns(cx);
        let count = self.entries(cx).len();
        let Some(target) = std::iter::once(entry)
            .chain(0..count)
            .find(|index| self.saved_text_at(*index, cx).as_deref() == Some(text))
        else {
            return false;
        };
        let Some(turn) = self.turn_for_entry(target) else {
            return false;
        };
        self.list.pause_following_tail();
        self.list.scroll_to(gpui::ListOffset {
            item_ix: turn,
            offset_in_item: px(0.),
        });
        if matches!(self.entries(cx).get(target), Some(Entry::User { .. })) {
            self.expanded_users.insert(target);
        }
        self.revealed_turn = Some(turn);
        self._revealed_reset = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEALED_HIGHLIGHT).await;
            this.update(cx, |this, cx| {
                this.revealed_turn = None;
                cx.notify();
            })
            .ok();
        });
        cx.notify();
        true
    }

    fn saved_text_at(&self, entry: usize, cx: &App) -> Option<String> {
        let entries = self.entries(cx);
        match entries.get(entry)? {
            Entry::User { text, .. } => Some(text.to_string()),
            Entry::Assistant { .. } => {
                let turn = self.turns.get(self.turn_for_entry(entry)?)?;
                let messages: Vec<usize> = turn
                    .items
                    .iter()
                    .copied()
                    .filter(|index| matches!(entries.get(*index), Some(Entry::Assistant { .. })))
                    .collect();
                (messages.first() == Some(&entry))
                    .then(|| CopySource::Messages(messages).text(self, cx))
            }
            _ => None,
        }
    }

    fn show_done(&mut self, key: SharedString, duration: Duration, cx: &mut Context<Self>) {
        self.copied = Some(key.clone());
        self._copied_reset = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update(cx, |this, cx| {
                if this.copied.as_ref() == Some(&key) {
                    this.copied = None;
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
    }

    fn message_style(window: &Window, cx: &App) -> MarkdownStyle {
        let colors = cx.theme().colors();
        let accent = accent(cx);
        let mut style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
        style.base_text_style.font_size = ui(14.).into();
        style.base_text_style.line_height = ui(22.).into();
        style.base_text_style.color = colors.text;
        style.paragraph_spacing = px(MD_BLOCK_GAP);
        style.soft_break_as_hard_break = true;
        style.list_spacing = px(MD_BLOCK_GAP);
        style.table_cell_padding = point(px(12.), px(12.));
        style.container_style.margin.bottom = Some(px(-MD_BLOCK_GAP).into());
        style.heading.margin.top = Some(px(0.).into());
        style.heading.margin.bottom = Some(px(MD_BLOCK_GAP).into());
        let is_light = cx.theme().appearance.is_light();
        style.inline_code = TextStyleRefinement {
            color: Some(accent),
            background_color: Some(accent.opacity(if is_light { 0.10 } else { 0.12 })),
            ..code_text_style(cx)
        };
        style.link = TextStyleRefinement {
            color: Some(colors.text),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(colors.text_muted),
                wavy: false,
            }),
            ..Default::default()
        };
        let mut code_block = StyleRefinement::default();
        code_block.padding.left = Some(px(12.).into());
        code_block.padding.right = Some(px(12.).into());
        code_block.padding.top = Some(px(10.).into());
        code_block.padding.bottom = Some(px(10.).into());
        code_block.text = TextStyleRefinement {
            font_size: Some(px(12.5).into()),
            line_height: Some(px(18.).into()),
            ..code_text_style(cx)
        };
        style.code_block = code_block;
        let heading = |size: f32, line_height: f32| {
            Some(TextStyleRefinement {
                font_size: Some(ui(size).into()),
                line_height: Some(ui(line_height).into()),
                font_weight: Some(FontWeight::SEMIBOLD),
                color: Some(colors.text),
                ..Default::default()
            })
        };
        style.heading_level_styles = Some(HeadingLevelStyles {
            h1: heading(19., 27.),
            h2: heading(16., 24.),
            h3: heading(15., 22.),
            h4: heading(14., 22.),
            h5: heading(14., 22.),
            h6: heading(14., 22.),
        });
        style.rule_color = colors.border;
        style.block_quote_border_color = accent.opacity(0.6);
        style.block_quote_border_width = px(2.);
        style.block_quote = TextStyleRefinement {
            color: Some(colors.text_muted),
            ..Default::default()
        };
        style.selection_background_color = accent.opacity(if is_light { 0.24 } else { 0.35 });
        style
    }

    fn thought_style(window: &Window, cx: &App) -> MarkdownStyle {
        let faint = text_faint(cx);
        let mut style = Self::message_style(window, cx);
        style.base_text_style.font_size = ui(THOUGHT_BODY_SIZE).into();
        style.base_text_style.line_height = px(OUTPUT_LINE_HEIGHT).into();
        // Markdown body text inherits its size from the container, not from base_text_style.
        style.container_style.text.font_size = Some(ui(THOUGHT_BODY_SIZE).into());
        style.base_text_style.color = faint;
        style.paragraph_spacing = px(OUTPUT_LINE_HEIGHT);
        style.list_spacing = px(OUTPUT_LINE_HEIGHT);
        style.container_style.margin.bottom = Some(px(-OUTPUT_LINE_HEIGHT).into());
        style.heading.margin.bottom = Some(px(OUTPUT_LINE_HEIGHT).into());
        style.inline_code = TextStyleRefinement {
            color: Some(faint),
            ..code_text_style(cx)
        };
        style.link = TextStyleRefinement {
            color: Some(faint),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(faint),
                wavy: false,
            }),
            ..Default::default()
        };
        let mut code_block = StyleRefinement::default();
        code_block.margin.bottom = Some(px(OUTPUT_LINE_HEIGHT).into());
        code_block.text = TextStyleRefinement {
            font_size: Some(ui(THOUGHT_CODE_SIZE).into()),
            line_height: Some(px(OUTPUT_LINE_HEIGHT).into()),
            color: Some(faint),
            ..code_text_style(cx)
        };
        style.code_block = code_block;
        let heading = || {
            Some(TextStyleRefinement {
                font_size: Some(ui(THOUGHT_BODY_SIZE).into()),
                line_height: Some(px(OUTPUT_LINE_HEIGHT).into()),
                font_weight: Some(FontWeight::SEMIBOLD),
                color: Some(faint),
                ..Default::default()
            })
        };
        style.heading_level_styles = Some(HeadingLevelStyles {
            h1: heading(),
            h2: heading(),
            h3: heading(),
            h4: heading(),
            h5: heading(),
            h6: heading(),
        });
        style.block_quote = TextStyleRefinement {
            color: Some(faint),
            ..Default::default()
        };
        style
    }

    fn table_actions(&self, message_key: usize, cx: &Context<Self>) -> TableActionsFn {
        let view: WeakEntity<Self> = cx.entity().downgrade();
        let copied = self.copied.clone();
        Arc::new(move |table, range, _, cx| {
            let key: SharedString = format!("table-{message_key}-{}", range.start).into();
            let is_copied = copied.as_ref() == Some(&key);
            let muted = cx.theme().colors().text_muted;
            let table = table.to_string();
            let view = view.clone();
            h_flex()
                .id(ElementId::Name(key.clone()))
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .h(px(CODE_ACTION_SIZE))
                .px(px(6.))
                .gap(px(4.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(10.5))
                .text_color(muted)
                .bg(cx.theme().colors().editor_background)
                .border_1()
                .border_color(cx.theme().colors().border)
                .when(!is_copied, |this| {
                    this.invisible()
                        .group_hover(TABLE_GROUP, |style| style.visible())
                })
                .hover(|style| style.bg(ink(0.08, cx)))
                .tooltip(Tooltip::text(t!("Copy table as Markdown")))
                .child(
                    icon(
                        if is_copied {
                            IconName::AgentCheck
                        } else {
                            IconName::AgentCopy
                        },
                        12.,
                    )
                    .text_color(muted),
                )
                .when(is_copied, |this| this.child(t!("Copied")))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let key = key.clone();
                    let table = table.clone();
                    view.update(cx, |this, cx| this.copy(key, table, cx)).ok();
                })
                .into_any_element()
        })
    }

    fn code_block_renderer(&self, message_key: usize, cx: &Context<Self>) -> CodeBlockRenderer {
        let view: WeakEntity<Self> = cx.entity().downgrade();
        let view_for_hide = view.clone();
        let copied = self.copied.clone();
        CodeBlockRenderer::Custom {
            render: Arc::new(move |kind, parsed, range, metadata, _, cx| {
                let colors = cx.theme().colors();
                let language: SharedString = match kind {
                    CodeBlockKind::FencedLang(language) => language.clone(),
                    CodeBlockKind::FencedSrc(path) => path
                        .path
                        .rsplit(['/', '\\'])
                        .next()
                        .map(|name| SharedString::from(name.to_string()))
                        .unwrap_or_default(),
                    _ => SharedString::default(),
                };
                let code = parsed
                    .source()
                    .get(metadata.content_range)
                    .unwrap_or_default()
                    .to_string();
                let key: SharedString = format!("code-{message_key}-{}", range.start).into();
                let is_copied = copied.as_ref() == Some(&key);
                let view = view.clone();
                let is_mermaid = language.eq_ignore_ascii_case("mermaid");
                let diagram = if is_mermaid {
                    view.upgrade().map(|chat| {
                        let shown_source =
                            chat.read(cx).diagram_sources_shown.contains(code.trim_end());
                        let diagram = chat.read(cx).diagram(&code, cx);
                        (shown_source, diagram)
                    })
                } else {
                    None
                };
                let toggle_key = key.clone();
                let toggle_code = code.trim_end().to_string();
                let diagram_view = view.clone();
                let muted = colors.text_muted;
                let ready_diagram = diagram.as_ref().and_then(|(shown_source, diagram)| {
                    matches!(diagram, Some(mermaid::Diagram::Ready { .. }))
                        .then_some(*shown_source)
                });
                let failure = diagram.as_ref().and_then(|(_, diagram)| match diagram {
                    Some(mermaid::Diagram::Failed(error)) => {
                        Some(t!("Couldn't draw this diagram: {error}", error = error))
                    }
                    _ => None,
                });
                let warning = cx.theme().status().warning;
                div()
                    .w_full()
                    .min_w_0()
                    .mb(px(MD_BLOCK_GAP))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(ink(0.035, cx))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .h(px(CODE_HEADER_HEIGHT))
                            .flex_none()
                            .pl(px(12.))
                            .pr(px(5.))
                            .justify_between()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(ink(0.02, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .text_color(muted)
                                    .child(language),
                            )
                            .child(
                                h_flex()
                                    .flex_none()
                                    .gap(px(2.))
                                    .when_some(failure, |this, failure| {
                                        this.child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("{toggle_key}-failure").into(),
                                                ))
                                                .size(px(CODE_ACTION_SIZE))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .tooltip(Tooltip::text(failure))
                                                .child(
                                                    icon(IconName::AgentDangerTriangle, 13.)
                                                        .text_color(warning),
                                                ),
                                        )
                                    })
                                    .when_some(ready_diagram, |this, shown_source| {
                                        let view = diagram_view.clone();
                                        this.child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("{toggle_key}-toggle").into(),
                                                ))
                                                .size(px(CODE_ACTION_SIZE))
                                                .rounded(px(6.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(|style| style.bg(ink(0.08, cx)))
                                                .tooltip(Tooltip::text(if shown_source {
                                                    t!("Show diagram")
                                                } else {
                                                    t!("Show source")
                                                }))
                                                .child(
                                                    icon(
                                                        if shown_source {
                                                            IconName::Eye
                                                        } else {
                                                            IconName::FileCode
                                                        },
                                                        13.,
                                                    )
                                                    .text_color(muted),
                                                )
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    let code = toggle_code.clone();
                                                    view.update(cx, |this, cx| {
                                                        if !this.diagram_sources_shown.remove(&code)
                                                        {
                                                            this.diagram_sources_shown.insert(code);
                                                        }
                                                        cx.notify();
                                                    })
                                                    .ok();
                                                }),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .id(ElementId::Name(key.clone()))
                                            .h(px(CODE_ACTION_SIZE))
                                            .px(px(6.))
                                            .gap(px(4.))
                                            .rounded(px(5.))
                                            .cursor_pointer()
                                            .text_size(px(10.5))
                                            .text_color(muted)
                                            .hover(|style| style.bg(ink(0.08, cx)))
                                            .tooltip(Tooltip::text(t!("Copy code")))
                                            .child(
                                                icon(
                                                    if is_copied {
                                                        IconName::AgentCheck
                                                    } else {
                                                        IconName::AgentCopy
                                                    },
                                                    12.,
                                                )
                                                .text_color(muted),
                                            )
                                            .when(is_copied, |this| this.child(t!("Copied")))
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                let key = key.clone();
                                                let code = code.clone();
                                                view.update(cx, |this, cx| this.copy(key, code, cx))
                                                    .ok();
                                            }),
                                    ),
                            ),
                    )
                    .when_some(
                        diagram.and_then(|(shown_source, diagram)| match diagram {
                            Some(diagram @ mermaid::Diagram::Ready { .. }) if !shown_source => {
                                Some(diagram)
                            }
                            _ => None,
                        }),
                        |this, diagram| this.child(render_diagram(diagram, diagram_view.clone())),
                    )
            }),
            transform: None,
            hide_body: Some(Arc::new({
                let view = view_for_hide;
                move |kind, code, cx| {
                    let is_mermaid = matches!(kind, CodeBlockKind::FencedLang(language) if language.eq_ignore_ascii_case("mermaid"));
                    is_mermaid
                        && view.upgrade().is_some_and(|chat| {
                            let chat = chat.read(cx);
                            !chat.diagram_sources_shown.contains(code.trim_end())
                                && matches!(
                                    chat.diagram(code, cx),
                                    Some(mermaid::Diagram::Ready { .. })
                                )
                        })
                }
            })),
        }
    }

    fn sync_turns(&mut self, cx: &App) {
        let turns = group_turns(self.entries(cx));
        let old_count = self.turns.len();
        let unchanged = self
            .turns
            .iter()
            .zip(&turns)
            .take_while(|(old, new)| old.user == new.user)
            .count();
        // The growing last turn re-measures itself while visible; splicing it would reset the scroll.
        if unchanged < old_count || turns.len() > old_count {
            let start = unchanged.min(old_count);
            self.list.splice(start..old_count, turns.len() - start);
        }
        self.turns = turns;
        self.sync_compare_columns(cx);
    }

    fn sync_compare_columns(&mut self, cx: &App) {
        let session = self.session.read(cx);
        let ids: Vec<String> = session
            .columns()
            .iter()
            .map(|column| column.id().to_string())
            .collect();
        self.compare_lists.retain(|id, _| ids.contains(id));
        self.compare_turns.retain(|id, _| ids.contains(id));
        for id in ids {
            let Some(column) = session.column(&id) else {
                continue;
            };
            let turns = group_turns(column.entries());
            let previous = self.compare_turns.get(&id);
            let old_count = previous.map_or(0, Vec::len);
            let unchanged = previous.map_or(0, |old| {
                old.iter()
                    .zip(&turns)
                    .take_while(|(old, new)| old.user == new.user)
                    .count()
            });
            let list = self.compare_lists.entry(id.clone()).or_insert_with(|| {
                let list = ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW));
                list.set_follow_mode(FollowMode::Tail);
                list
            });
            if unchanged < old_count || turns.len() > old_count {
                let start = unchanged.min(old_count);
                list.splice(start..old_count, turns.len() - start);
            }
            self.compare_turns.insert(id, turns);
        }
    }

    fn render_turn(&mut self, turn_index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(Turn { user, items }) = self.turns.get(turn_index).cloned() else {
            return div().into_any_element();
        };
        let entries = self.entries(cx);
        let is_working = self.is_working(cx);
        let is_first_turn = turn_index == 0;
        let is_last_turn = turn_index + 1 == self.turns.len();
        let leading_gap = if is_first_turn && user.is_none() {
            0.
        } else {
            SPACE_LG
        };
        let undelivered = user.filter(|index| {
            self.subagent.is_none()
                && matches!(entries.get(*index), Some(Entry::User { undelivered: true, .. }))
        });
        let message_style = Self::message_style(window, cx);
        let user_text = user.and_then(|index| self.user_markdown(index, cx));
        let user_style = Self::user_style(window, cx);
        let painted_turns = self.painted_turns.clone();
        let turn = v_flex()
            .relative()
            .w_full()
            .when(self.revealed_turn == Some(turn_index), |this| {
                this.rounded(px(12.)).bg(accent(cx).opacity(0.08))
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        painted_turns.borrow_mut().insert(turn_index, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .pt(px(if is_first_turn {
                self.first_row_inset()
            } else {
                SPACE_LG
            }))
            .when(is_last_turn, |this| this.pb(px(TRANSCRIPT_BOTTOM_PAD)))
            .when_some(user, |this, index| {
                this.child(self.render_user_message(index, user_text, user_style, cx))
            })
            .when(
                !items.is_empty() || (is_last_turn && is_working),
                |this| {
                    this.child(self.render_assistant_turn(
                        turn_index,
                        &items,
                        is_last_turn,
                        leading_gap,
                        &message_style,
                        window,
                        cx,
                    ))
                },
            )
            .when_some(undelivered, |this, index| {
                this.child(self.render_retry(index, cx))
            });
        column(turn, self.gutter()).into_any_element()
    }

    fn hover_strip(
        &self,
        group: SharedString,
        at: i64,
        copy: Option<(SharedString, CopySource)>,
        save: Option<SaveTarget>,
        editable: bool,
        align_end: bool,
        compare_prompt: Option<Prompt>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let timestamp = chrono::DateTime::from_timestamp(at, 0)
            .filter(|_| at > 0)
            .map(|time| {
                time.with_timezone(&chrono::Local)
                    .format(&t!("%b %-d, %-I:%M %p"))
                    .to_string()
            });
        let muted = cx.theme().colors().text_muted;
        h_flex()
            .h(px(SPACE_SM + SPACE_MD * 2.))
            .pt(px(SPACE_SM))
            .w_full()
            .when(align_end, |this| this.justify_end())
            .gap(px(SPACE_SM))
            .child(
                h_flex()
                    .gap(px(SPACE_SM))
                    .visible_on_hover(group.clone())
                    .when_some(timestamp, |this, timestamp| {
                        this.child(
                            div()
                                .text_size(ui(12.))
                                .text_color(muted.opacity(0.55))
                                .child(timestamp),
                        )
                    })
                    .when(editable, |this| {
                        this.child(
                            div()
                                .id("edit-last-message")
                                .size(px(SPACE_MD * 2.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|style| style.bg(ink(0.08, cx)))
                                .tooltip(Tooltip::text(t!("Edit message")))
                                .child(icon(IconName::AgentPen, 14.).text_color(muted))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.edit_last_message(window, cx)
                                })),
                        )
                    })
                    .when_some(copy, |this, (copy_key, copy_source)| {
                        let is_copied = self.copied.as_ref() == Some(&copy_key);
                        this.child(
                            div()
                                .id(ElementId::Name(copy_key.clone()))
                                .size(px(SPACE_MD * 2.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(|style| style.bg(ink(0.08, cx)))
                                .tooltip(Tooltip::text(t!("Copy message")))
                                .child(
                                    icon(
                                        if is_copied {
                                            IconName::AgentCheck
                                        } else {
                                            IconName::AgentCopy
                                        },
                                        14.,
                                    )
                                    .text_color(muted),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let text = copy_source.text(this, cx);
                                    this.copy(copy_key.clone(), text, cx)
                                })),
                        )
                    }),
            )
            .when_some(save, |this, target| {
                let chat_id = self.session.read(cx).metadata().id.clone();
                let saved = self
                    .store
                    .read(cx)
                    .saved_text(&chat_id, target.entry)
                    .is_some_and(|saved| saved == target.source.text(self, cx));
                this.child(
                    div()
                        .id(("save-message", target.entry))
                        .size(px(SPACE_MD * 2.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .visible_on_hover(group.clone())
                        .hover(|style| style.bg(ink(0.08, cx)))
                        .tooltip(Tooltip::text(if saved {
                            tc!("chat", "Remove from saved")
                        } else {
                            tc!("chat", "Save message")
                        }))
                        .child(
                            icon(
                                if saved {
                                    IconName::AgentBookmarkFilled
                                } else {
                                    IconName::AgentBookmark
                                },
                                14.,
                            )
                            .text_color(if saved {
                                accent(cx)
                            } else {
                                muted
                            }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            let text = target.source.text(this, cx);
                            this.store.update(cx, |store, cx| {
                                store.toggle_saved_message(
                                    &chat_id,
                                    target.entry,
                                    text,
                                    target.from_agent,
                                    cx,
                                )
                            });
                        })),
                )
            })
            .when_some(compare_prompt, |this, prompt| {
                let view = self.this.clone();
                let selection = self.compare_selection.clone();
                let handle = self.compare_menu.clone();
                let session_kind = self.session.read(cx).kind();
                let menu_id = format!("run-in-other-agents-{group}");
                this.child(
                    PopoverMenu::new(menu_id)
                        .trigger_with_tooltip(
                            IconButton::new(
                                format!("run-in-other-agents-trigger-{group}"),
                                IconName::AgentGitBranch,
                            )
                            .icon_size(IconSize::Small)
                            .visible_on_hover(group.clone()),
                            Tooltip::text(t!("Run in other agents…")),
                        )
                        .anchor(gpui::Anchor::TopRight)
                        .menu(move |window, cx| {
                            let view = view.clone();
                            let selection = selection.clone();
                            let handle = handle.clone();
                            let prompt = prompt.clone();
                            Some(ContextMenu::build_persistent(
                                window,
                                cx,
                                move |menu, _, _| {
                                    let chosen = selection.borrow().clone();
                                    let mut menu = menu.header(t!("Compare agents"));
                                    for kind in AgentKind::ALL {
                                        if kind == session_kind {
                                            continue;
                                        }
                                        let is_on = chosen.contains(&kind);
                                        let view = view.clone();
                                        let selection = selection.clone();
                                        menu = menu.item(
                                            ContextMenuEntry::new(kind.label())
                                                .toggleable(IconPosition::Start, is_on)
                                                .handler(move |_, cx| {
                                                    let mut chosen = selection.borrow_mut();
                                                    if let Some(index) =
                                                        chosen.iter().position(|item| *item == kind)
                                                    {
                                                        chosen.remove(index);
                                                    } else if chosen.len() < 3 {
                                                        chosen.push(kind);
                                                    }
                                                    drop(chosen);
                                                    view.update(cx, |_, cx| cx.notify()).log_err();
                                                }),
                                        );
                                    }
                                    menu.separator().item(
                                        ContextMenuEntry::new(t!("Run comparison"))
                                            .disabled(chosen.is_empty())
                                            .handler({
                                                let view = view.clone();
                                                let prompt = prompt.clone();
                                                let handle = handle.clone();
                                                let selection = selection.clone();
                                                move |window, cx| {
                                                    let kinds =
                                                        std::mem::take(&mut *selection.borrow_mut());
                                                    if kinds.is_empty() {
                                                        return;
                                                    }
                                                    view.update(cx, |view, cx| {
                                                        view.session.update(cx, |session, cx| {
                                                            session.fan_out(
                                                                prompt.clone(),
                                                                kinds,
                                                                cx,
                                                            )
                                                        });
                                                    })
                                                    .log_err();
                                                    // Hiding here would re-enter the menu's own update.
                                                    let handle = handle.clone();
                                                    window
                                                        .defer(cx, move |_, cx| handle.hide(cx));
                                                }
                                            }),
                                    )
                                },
                            ))
                        }),
                )
            })
    }

    fn user_markdown(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Entity<Markdown>> {
        let Some(Entry::User { text, .. }) = self.entries(cx).get(index) else {
            return None;
        };
        let text = text.clone();
        if let Some(markdown) = self.user_markdown.get(&index)
            && markdown.read(cx).source() == text.as_ref()
        {
            return Some(markdown.clone());
        }
        let markdown = cx.new(|cx| {
            Markdown::new_with_options(
                text,
                None,
                None,
                MarkdownOptions {
                    parse_links_only: true,
                    parse_block_quotes: true,
                    ..Default::default()
                },
                cx,
            )
        });
        self.highlight_new_message(index, &markdown, cx);
        self.user_markdown.insert(index, markdown.clone());
        Some(markdown)
    }

    fn user_style(window: &Window, cx: &App) -> MarkdownStyle {
        let mut style = Self::message_style(window, cx);
        style.base_text_style.line_height = ui(USER_LINE_HEIGHT).into();
        style.container_style.text.font_size = Some(ui(14.).into());
        style.container_style.text.line_height = Some(ui(USER_LINE_HEIGHT).into());
        style.container_style.margin.bottom = None;
        style.paragraph_spacing = px(0.);
        style
    }

    fn render_user_message(
        &self,
        index: usize,
        markdown: Option<Entity<Markdown>>,
        style: MarkdownStyle,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(Entry::User {
            text,
            at,
            attachments,
            skills,
            ..
        }) = self.entries(cx).get(index)
        else {
            return div().into_any_element();
        };
        let text = text.clone();
        let attachments = attachments.clone();
        let compare_prompt = (self.subagent.is_none()).then(|| Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
            title_hint: None,
        });
        let editable =
            self.subagent.is_none() && self.session.read(cx).editable_message() == Some(index);
        let line_count = text.lines().count();
        let collapsible =
            line_count > USER_COLLAPSED_LINES || text.chars().count() > USER_COLLAPSE_CHARS;
        let expanded = self.expanded_users.contains(&index);
        let collapsed = collapsible && !expanded;
        let group: SharedString = format!("agent-user-{index}").into();
        let toggle_group: SharedString = format!("agent-user-toggle-{index}").into();
        let colors = cx.theme().colors();
        let bubble_background = if cx.theme().appearance.is_light() {
            wash(0.04, cx)
        } else {
            wash(0.08, cx)
        };
        let user_text = markdown.map(|markdown| MarkdownElement::new(markdown, style));
        let copy = (!text.trim().is_empty()).then(|| {
            (
                SharedString::from(format!("copy-user-{index}")),
                CopySource::Text(text.clone()),
            )
        });
        let save = (self.subagent.is_none() && !text.trim().is_empty()).then(|| SaveTarget {
            entry: index,
            source: CopySource::Text(text.clone()),
            from_agent: false,
        });
        v_flex()
            .group(group.clone())
            .w_full()
            .items_end()
            .when(!attachments.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_none()
                        .flex_wrap()
                        .justify_end()
                        .items_start()
                        .gap(px(8.))
                        .px(px(4.))
                        .pt(px(4.))
                        .pb(px(6.))
                        .children(attachments.into_iter().enumerate().map(|(position, path)| {
                            div()
                                .id(SharedString::from(format!(
                                    "agent-sent-image-{index}-{position}"
                                )))
                                .flex_none()
                                .w(px(ATTACHMENT_THUMB_WIDTH))
                                .h(px(ATTACHMENT_THUMB_HEIGHT))
                                .rounded(px(8.))
                                .overflow_hidden()
                                .border_1()
                                .border_color(hairline(0.11, cx))
                                .bg(ink(0.035, cx))
                                .cursor_pointer()
                                .child(
                                    img(path.clone())
                                        .w(px(ATTACHMENT_THUMB_WIDTH - 2.))
                                        .h(px(ATTACHMENT_THUMB_HEIGHT - 2.))
                                        .rounded(px(7.))
                                        .object_fit(ObjectFit::Cover),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_image(path.clone(), window, cx)
                                }))
                        })),
                )
            })
            .child(
                v_flex()
                    .when(text.trim().is_empty(), |this| this.hidden())
                    .min_w_0()
                    .max_w(px(CONTENT_WIDTH * 0.8))
                    .px(px(16.))
                    .py(px(10.))
                    .rounded(px(16.))
                    .bg(bubble_background)
                    .text_size(ui(14.))
                    .line_height(ui(USER_LINE_HEIGHT))
                    .text_color(colors.text)
                    .map(|this| {
                        if collapsed {
                            this.child(
                                div()
                                    .max_h(ui(USER_LINE_HEIGHT * USER_COLLAPSED_LINES as f32))
                                    .overflow_hidden()
                                    .children(user_text),
                            )
                            .child(div().h(ui(USER_LINE_HEIGHT)).child("..."))
                        } else {
                            this.children(user_text)
                        }
                    })
                    .when(collapsible, |this| {
                        this.child(
                            div().mt(px(USER_TOGGLE_GAP)).flex().items_start().child(
                                h_flex()
                                    .id(("agent-user-expand", index))
                                    .group(toggle_group.clone())
                                    .gap(px(5.))
                                    .text_size(ui(14.))
                                    .line_height(ui(USER_LINE_HEIGHT))
                                    .text_color(colors.text_muted)
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(colors.text))
                                    .child(if expanded {
                                        t!("Show less")
                                    } else {
                                        t!("Show more")
                                    })
                                    .child(
                                        icon(
                                            if expanded {
                                                IconName::AgentArrowUp
                                            } else {
                                                IconName::AgentArrowDown
                                            },
                                            12.,
                                        )
                                        .text_color(colors.text_muted)
                                        .group_hover(toggle_group, |style| {
                                            style.text_color(colors.text)
                                        }),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.expanded_users.remove(&index) {
                                            this.expanded_users.insert(index);
                                        }
                                        cx.notify();
                                    })),
                            ),
                        )
                    }),
            )
            .child(
                self.hover_strip(
                    group,
                    *at,
                    copy,
                    save,
                    editable,
                    true,
                    compare_prompt,
                    cx,
                ),
            )
            .into_any_element()
    }

    fn render_retry(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .id(("agent-retry", index))
            .gap(px(SPACE_SM))
            .pt(px(SPACE_LG))
            .text_size(ui(12.))
            .text_color(cx.theme().status().error)
            .cursor_pointer()
            .child(t!("Not delivered. Click to retry."))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.session
                    .update(cx, |session, cx| session.retry_undelivered(index, cx))
            }))
            .into_any_element()
    }

    fn group_header(
        &self,
        id: ElementId,
        open: bool,
        title: AnyElement,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = cx.theme().colors();
        let muted = colors.text_muted;
        let text = colors.text;
        let rotation = if open {
            0.
        } else {
            -std::f32::consts::FRAC_PI_2
        };
        h_flex()
            .id(id)
            .relative()
            .gap(px(GROUP_HEADER_GAP))
            .pr(px(4.))
            .h(px(TOOL_GROUP_HEADER_HEIGHT))
            .cursor_pointer()
            .text_size(px(TOOL_TEXT_SIZE))
            .line_height(px(TOOL_LINE_HEIGHT))
            .text_color(muted)
            .hover(|style| style.text_color(text))
            .child(
                div()
                    .w(px(GROUP_CHEVRON_WIDTH))
                    .h(px(TOOL_LINE_HEIGHT))
                    .flex_none()
                    .relative()
                    .child(
                        icon(IconName::AgentArrowDown, 14.)
                            .absolute()
                            .left(px(TREE_TRUNK_X - 7.))
                            .top(px(2.))
                            .with_transformation(Transformation::rotate(radians(rotation)))
                            .text_color(muted),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .h(px(TOOL_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(title),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_assistant_turn(
        &self,
        turn_index: usize,
        items: &[usize],
        is_last_turn: bool,
        leading_gap: f32,
        message_style: &MarkdownStyle,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let entries = self.entries(cx);
        let is_working = self.is_working(cx);
        let last_entry = entries.len().saturating_sub(1);
        let group: SharedString = format!("agent-turn-{turn_index}").into();
        let mut rows: Vec<(TranscriptRow, AnyElement)> = Vec::new();
        let all_items = items;
        let reply_position = items
            .iter()
            .rposition(|index| matches!(entries[*index], Entry::Assistant { .. }));
        let compact = AgentChatSettings::get_global(cx).compact_transcript
            && !(is_working && is_last_turn)
            && reply_position.is_some_and(|position| position > 0);
        let items = match reply_position {
            Some(position) if compact && !self.expanded_work.contains(&turn_index) => {
                &items[position..]
            }
            _ => items,
        };
        if compact {
            let started = all_items
                .first()
                .and_then(|first| first.checked_sub(1))
                .and_then(|index| match &entries[index] {
                    Entry::User { at, .. } => Some(*at),
                    _ => None,
                });
            let finished = all_items.iter().rev().find_map(|index| match &entries[*index] {
                Entry::Assistant { at, .. } | Entry::User { at, .. } => Some(*at),
                _ => None,
            });
            let label = match (started, finished) {
                (Some(started), Some(finished)) if finished > started => t!(
                    "Worked for {duration}",
                    duration = format_elapsed((finished - started) as u64)
                )
                .to_string(),
                _ => t!("Worked").to_string(),
            };
            let open = self.expanded_work.contains(&turn_index);
            rows.push((
                TranscriptRow::ToolGroup,
                self.group_header(
                    ("agent-worked", turn_index).into(),
                    open,
                    SharedString::from(label).into_any_element(),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded_work.remove(&turn_index) {
                        this.expanded_work.insert(turn_index);
                    }
                    cx.notify();
                }))
                .into_any_element(),
            ));
        }
        let is_agent = |index: usize| {
            matches!(&entries[index], Entry::Tool(tool) if tool.call.is_subagent_spawn())
        };
        let mut cursor = 0;
        while cursor < items.len() {
            let index = items[cursor];
            match &entries[index] {
                Entry::Tool(_) | Entry::Thinking(_) => {
                    let genus = is_agent(index);
                    let end = items[cursor..]
                        .iter()
                        .position(|index| {
                            !matches!(entries[*index], Entry::Tool(_) | Entry::Thinking(_))
                                || is_agent(*index) != genus
                        })
                        .map_or(items.len(), |offset| cursor + offset);
                    let group_items = &items[cursor..end];
                    let is_live = is_working && group_items.contains(&last_entry);
                    rows.push((
                        TranscriptRow::ToolGroup,
                        self.render_tool_group(group_items, is_live, window, cx),
                    ));
                    cursor = end;
                }
                Entry::Assistant { markdown, .. } => {
                    let view = cx.entity().downgrade();
                    let link_view = view.clone();
                    let cwd = self.session.read(cx).metadata().cwd.clone();
                    let menu_markdown = markdown.clone();
                    rows.push((
                        TranscriptRow::Other,
                        div()
                            .w_full()
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                                    if let Some(url) =
                                        menu_markdown.read(cx).context_menu_link().cloned()
                                    {
                                        this.show_link_menu(url, event.position, window, cx);
                                        cx.stop_propagation();
                                    }
                                }),
                            )
                            .with_animation(
                                ("agent-reply-fade", index),
                                Animation::new(FADE_IN).with_easing(ease_out_quint()),
                                |this, delta| this.opacity(delta),
                            )
                            .child(
                                MarkdownElement::new(markdown.clone(), message_style.clone())
                                    .code_block_renderer(self.code_block_renderer(index, cx))
                                    .table_actions(self.table_actions(index, cx))
                                    .on_url_click(move |url, window, cx| {
                                        link_view
                                            .update(cx, |this, cx| this.open_link(url, window, cx))
                                            .ok();
                                    })
                                    .on_code_span_link(move |text, cx| {
                                        view.upgrade()?.read(cx).code_span_url(text, &cwd)
                                    }),
                            )
                            .into_any_element(),
                    ));
                    cursor += 1;
                }
                Entry::Notice { text, is_error } => {
                    let text = crate::session::translated_notice(text);
                    rows.push((
                        TranscriptRow::Other,
                        if *is_error {
                            self.render_error(index, text, cx)
                        } else {
                            div()
                                .text_size(ui(12.))
                                .text_color(cx.theme().colors().text_muted)
                                .child(text)
                                .into_any_element()
                        },
                    ));
                    cursor += 1;
                }
                Entry::Image { path } => {
                    let path = path.clone();
                    let layout = self.generated_image_layout(&path);
                    let group = SharedString::from(format!("agent-generated-image-{index}"));
                    let download = {
                        let image = image_viewer::ChatImage::File(path.clone());
                        let downloaded = self.copied.as_ref() == Some(&image.download_key());
                        div()
                            .id(("agent-generated-image-download", index))
                            .absolute()
                            .top(px(8.))
                            .right(px(8.))
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(gpui::hsla(0., 0., 0., 0.55))
                            .cursor_pointer()
                            .hover(|style| style.bg(gpui::hsla(0., 0., 0., 0.75)))
                            .when(!downloaded, |this| this.visible_on_hover(group.clone()))
                            .tooltip(Tooltip::text(if downloaded {
                                t!("Saved to Downloads")
                            } else {
                                t!("Download")
                            }))
                            .child(
                                ui::Icon::new(if downloaded {
                                    IconName::Check
                                } else {
                                    IconName::Download
                                })
                                .size(ui::IconSize::Small)
                                .color(Color::Custom(gpui::white())),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.download_image(image.clone(), window, cx)
                            }))
                    };
                    rows.push((
                        TranscriptRow::Other,
                        div()
                            .id(("agent-generated-image", index))
                            .group(group)
                            .relative()
                            .max_w(px(GENERATED_IMAGE_MAX_WIDTH))
                            .max_h(px(GENERATED_IMAGE_MAX_HEIGHT))
                            .when_some(layout, |this, (width, aspect_ratio)| {
                                this.w_full().max_w(width).aspect_ratio(aspect_ratio)
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.))
                            .overflow_hidden()
                            .bg(ink(0.045, cx))
                            .cursor_pointer()
                            .child(
                                img(path.clone())
                                    .map(|image| match layout {
                                        Some(_) => image.size_full(),
                                        None => image
                                            .max_w(px(GENERATED_IMAGE_MAX_WIDTH))
                                            .max_h(px(GENERATED_IMAGE_MAX_HEIGHT)),
                                    })
                                    .rounded(px(12.))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .child(download)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_image(path.clone(), window, cx)
                            }))
                            .into_any_element(),
                    ));
                    cursor += 1;
                }
                Entry::User { .. } => cursor += 1,
            }
        }

        let settled = !(is_working && is_last_turn);
        let message_items: Vec<usize> = all_items
            .iter()
            .copied()
            .filter(|index| matches!(entries[*index], Entry::Assistant { .. }))
            .collect();
        let last_at = all_items
            .iter()
            .rev()
            .find_map(|index| match &entries[*index] {
                Entry::Assistant { at, .. } => Some(*at),
                _ => None,
            })
            .unwrap_or_default();
        let save = message_items
            .first()
            .filter(|_| self.subagent.is_none())
            .map(|entry| SaveTarget {
                entry: *entry,
                source: CopySource::Messages(message_items.clone()),
                from_agent: true,
            });
        let copy = (!message_items.is_empty()).then(|| {
            (
                SharedString::from(format!("copy-turn-{turn_index}")),
                CopySource::Messages(message_items),
            )
        });
        let show_strip = settled && !rows.is_empty() && (copy.is_some() || last_at > 0);

        let mut previous = None;
        let rows = rows.into_iter().map(|(kind, element)| {
            let gap = match previous {
                None => leading_gap,
                Some(previous) => top_gap(previous, kind),
            };
            previous = Some(kind);
            div().w_full().pt(px(gap)).child(element)
        });

        v_flex()
            .group(group.clone())
            .w_full()
            .children(rows)
            .when(show_strip, |this| {
                this.child(self.hover_strip(
                    group,
                    last_at,
                    copy,
                    save,
                    false,
                    false,
                    self.compare_prompt_for_turn(turn_index, cx),
                    cx,
                ))
            })
            .when(is_working && is_last_turn, |this| {
                this.child(self.render_working_trailer(cx))
            })
            .into_any_element()
    }

    fn render_working_trailer(&self, cx: &Context<Self>) -> AnyElement {
        let elapsed = self
            .working_since(cx)
            .map(|since| since.elapsed().as_secs())
            .unwrap_or(0);
        let label = if self.subagent.is_none() && self.session.read(cx).is_compacting() {
            t!("Compacting conversation…").to_string()
        } else {
            format!(
                "{}…",
                i18n::translate(flavour_word(self.flavour_seed, elapsed))
            )
        };
        let colors = cx.theme().colors();
        h_flex()
            .gap(px(SPACE_SM))
            .pt(px(SPACE_LG))
            .text_size(ui(11.))
            .child(gradient_spinner(
                format!("agent-working-{}", cx.entity_id()).into(),
                14.,
            ))
            .child(
                div()
                    .text_size(ui(12.))
                    .text_color(colors.text_muted)
                    .child(label),
            )
            .child(
                div()
                    .relative()
                    .top(px(1.))
                    .text_color(text_faint(cx))
                    .child(format_elapsed(elapsed)),
            )
            .into_any_element()
    }

    fn render_error(&self, index: usize, text: SharedString, cx: &Context<Self>) -> AnyElement {
        let danger = cx.theme().status().error;
        let danger_muted = mix(danger, cx.theme().colors().text, 0.28).opacity(0.8);
        let copy_key: SharedString = format!("copy-error-{index}").into();
        let is_copied = self.copied.as_ref() == Some(&copy_key);
        div()
            .py(px(4.))
            .w_full()
            .child(
                v_flex()
                    .w_full()
                    .overflow_hidden()
                    .gap(px(6.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(danger.opacity(0.16))
                    .bg(danger.opacity(0.05))
                    .px(px(10.))
                    .py(px(8.))
                    .text_size(px(12.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .bg(danger.opacity(0.12))
                                    .child(
                                        icon(IconName::AgentDangerTriangle, 12.)
                                            .text_color(danger_muted),
                                    ),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(danger_muted)
                                    .child(t!("Error")),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id(ElementId::Name(copy_key.clone()))
                                    .flex_none()
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(danger.opacity(0.12)))
                                    .tooltip(Tooltip::text(t!("Copy message")))
                                    .child(
                                        icon(
                                            if is_copied {
                                                IconName::AgentCheck
                                            } else {
                                                IconName::AgentCopy
                                            },
                                            12.,
                                        )
                                        .text_color(danger_muted),
                                    )
                                    .on_click(cx.listener({
                                        let text = text.to_string();
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.copy(copy_key.clone(), text.clone(), cx)
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .w_full()
                            .text_color(cx.theme().colors().text.opacity(0.8))
                            .child(text),
                    ),
            )
            .into_any_element()
    }

    fn group_summary(&self, items: &[usize], cx: &App) -> String {
        let entries = self.entries(cx);
        let mut tools = Vec::new();
        let mut thoughts = 0;
        for index in items {
            match &entries[*index] {
                Entry::Tool(tool) => {
                    tools.push((tool.call.clone(), tool.status == ToolStatus::Failed))
                }
                Entry::Thinking(_) => thoughts += 1,
                _ => {}
            }
        }
        let mut segments: Vec<String> = Vec::new();
        match thoughts {
            0 => {}
            1 => segments.push(t!("thought process").to_string()),
            count => segments.push(t!("thought {count} times", count = count).to_string()),
        }
        if !tools.is_empty() {
            segments.push(view::tool_group_summary(&tools));
        }
        let mut summary = segments.join(" · ");
        if let Some(first) = summary.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        summary
    }

    fn render_tool_group(
        &self,
        items: &[usize],
        is_live: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let entries = self.entries(cx);
        let collapses = items.iter().any(|index| match &entries[*index] {
            Entry::Tool(tool) => !tool.call.is_subagent_spawn(),
            _ => true,
        });
        if !collapses {
            return v_flex()
                .w_full()
                .pt(px(CHIPS_TOP_PAD))
                .children(
                    items
                        .iter()
                        .map(|index| self.render_subagent_chip(*index, cx)),
                )
                .into_any_element();
        }
        let group_key = match items.first().map(|index| &entries[*index]) {
            Some(Entry::Tool(tool)) => format!("tools-{}", tool.id),
            _ => format!("tools-at-{}", items.first().copied().unwrap_or_default()),
        };
        let open = self
            .group_overrides
            .get(&group_key)
            .copied()
            .unwrap_or(is_live);
        let summary: SharedString = self.group_summary(items, cx).into();
        let colors = cx.theme().colors();
        let title = if is_live {
            shimmer_title(
                summary,
                ElementId::Name(format!("{group_key}-shimmer").into()),
                colors.text_muted,
                colors.text,
            )
        } else {
            summary.into_any_element()
        };
        let header = self
            .group_header(
                ElementId::Name(format!("{group_key}-header").into()),
                open,
                title,
                cx,
            )
            .on_click(cx.listener({
                move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.group_overrides.insert(group_key.clone(), !open);
                    cx.notify();
                }
            }));

        if let [index] = items
            && let Entry::Thinking(markdown) = &entries[*index]
        {
            return v_flex()
                .w_full()
                .child(header)
                .when(open, |this| {
                    this.child(
                        div()
                            .pl(px(GROUP_CHEVRON_WIDTH + GROUP_HEADER_GAP))
                            .pb(px(6.))
                            .child(
                                MarkdownElement::new(
                                    markdown.clone(),
                                    Self::thought_style(window, cx),
                                )
                                .code_block_renderer(plain_code_block_renderer()),
                            ),
                    )
                })
                .into_any_element();
        }
        let row_count = items.len();
        v_flex()
            .w_full()
            .child(header)
            .when(open, |this| {
                this.child(
                    v_flex()
                        .pt(px(CHIPS_TOP_PAD))
                        .children(items.iter().enumerate().map(|(position, index)| {
                            self.render_tree_row(
                                *index,
                                position + 1 < row_count,
                                window,
                                cx,
                            )
                        })),
                )
            })
            .into_any_element()
    }

    fn render_tree_row(
        &self,
        index: usize,
        continues: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let entries = self.entries(cx);
        let colors = cx.theme().colors();
        let danger = cx.theme().status().error;
        let (key, icon_name, label, detail, failed): (String, IconName, SharedString, String, bool) =
            match &entries[index] {
                Entry::Tool(tool) => {
                    let (label, detail) = view::tool_chip_content(&tool.call);
                    (
                        format!("tool-{}", tool.id),
                        tool_icon(&tool.call),
                        label,
                        detail,
                        tool.status == ToolStatus::Failed,
                    )
                }
                Entry::Thinking(_) => (
                    format!("thought-{index}"),
                    IconName::AgentChatRoundLine,
                    t!("Thought process"),
                    String::new(),
                    false,
                ),
                _ => return div().into_any_element(),
            };
        let stats = match &entries[index] {
            Entry::Tool(tool) => tool
                .diff
                .as_ref()
                .map(|diff| self.diff_view(&tool.id, diff, cx))
                .map(|view| (view.additions, view.deletions)),
            _ => None,
        };
        let expanded = self.expanded_rows.contains(&key);
        let body = expanded.then(|| match &entries[index] {
            Entry::Tool(tool) => self.render_tool_detail(tool, cx),
            Entry::Thinking(markdown) => v_flex()
                .w_full()
                .min_w_0()
                .child(detail_separator())
                .child(
                    div().py(px(6.)).child(
                        MarkdownElement::new(markdown.clone(), Self::thought_style(window, cx))
                            .code_block_renderer(plain_code_block_renderer()),
                    ),
                )
                .into_any_element(),
            _ => div().into_any_element(),
        });
        let tint = if failed { danger } else { colors.text_muted };
        let text = colors.text;
        let hover_group: SharedString = format!("{key}-header").into();
        let hover_text = !failed;
        let header_row = h_flex()
            .group(hover_group.clone())
            .h(px(CHIP_CARD_HEIGHT))
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .text_size(px(TOOL_TEXT_SIZE))
            .line_height(px(TOOL_LINE_HEIGHT))
            .child(
                div()
                    .id(ElementId::Name(format!("{key}-label").into()))
                    .flex_none()
                    .h(px(TOOL_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .text_color(tint)
                    .when(hover_text, |this| {
                        this.group_hover(hover_group.clone(), |style| style.text_color(text))
                    })
                    .child(label),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("{key}-detail").into()))
                    .min_w_0()
                    .h(px(TOOL_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .when(detail.is_empty(), |this| this.hidden())
                    .truncate()
                    .text_color(tint)
                    .when(hover_text, |this| {
                        this.group_hover(hover_group.clone(), |style| style.text_color(text))
                    })
                    .child(div().min_w_0().truncate().child(detail)),
            )
            .when_some(stats, |this, (additions, deletions)| {
                let status = cx.theme().status();
                this.child(
                    h_flex()
                        .flex_none()
                        .gap(px(4.))
                        .font(code_font(cx))
                        .text_size(px(11.))
                        .when(additions > 0, |this| {
                            this.child(
                                div()
                                    .text_color(status.created)
                                    .child(format!("+{additions}")),
                            )
                        })
                        .when(deletions > 0, |this| {
                            this.child(
                                div()
                                    .text_color(status.deleted)
                                    .child(format!("−{deletions}")),
                            )
                        }),
                )
            })
            .child(
                div()
                    .size(px(18.))
                    .flex_none()
                    .opacity(0.)
                    .group_hover(hover_group.clone(), |style| style.opacity(1.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        icon(
                            if expanded {
                                IconName::AgentArrowDown
                            } else {
                                IconName::AgentArrowRight
                            },
                            12.,
                        )
                        .text_color(text_faint(cx))
                        .group_hover(hover_group, move |style| {
                            style.text_color(if failed { danger } else { text })
                        }),
                    ),
            );
        let card = v_flex()
            .ml(px(TREE_TEXT_GAP))
            .my(px((TREE_ROW_HEIGHT - CHIP_CARD_HEIGHT) / 2.))
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .child(
                div()
                    .id(ElementId::Name(key.clone().into()))
                    .h(px(CHIP_CARD_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(header_row)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if !this.expanded_rows.remove(&key) {
                            this.expanded_rows.insert(key.clone());
                        }
                        cx.notify();
                    })),
            )
            .children(body);
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .with_animation(
                ("agent-tree-row-fade", index),
                Animation::new(FADE_IN).with_easing(ease_out_quint()),
                |this, delta| this.opacity(delta),
            )
            .child(activity_rail(
                icon_name,
                tint,
                continues,
                hairline(0.12, cx),
            ))
            .child(card)
            .into_any_element()
    }

    fn render_subagent_chip(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let Some(Entry::Tool(tool)) = self.entries(cx).get(index) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors();
        let danger = cx.theme().status().error;
        let (label, detail) = view::tool_chip_content(&tool.call);
        let running = self.session.read(cx).subagent_running(&tool.id);
        let detail = running
            .then(|| self.subagent_activity(&tool.id, cx))
            .flatten()
            .unwrap_or(detail);
        let failed = tool.status == ToolStatus::Failed;
        let tint = if failed { danger } else { colors.text_muted };
        let model = tool.call.subagent_model().map(|model| model.to_string());
        let id = tool.id.clone();
        let call = tool.call.clone();
        div()
            .h(px(CHIP_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(
                div()
                    .id(SharedString::from(format!("subagent-{}", tool.id)))
                    .h(px(CHIP_CARD_HEIGHT))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .rounded(px(9.))
                    .border_1()
                    .border_color(hairline(0.07, cx))
                    .bg(ink(0.03, cx))
                    .cursor_pointer()
                    .hover(|style| style.bg(ink(0.05, cx)))
                    .tooltip(Tooltip::text(t!("Open subagent")))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_subagent(id.clone(), &call, window, cx)
                    }))
                    .child(
                        h_flex()
                            .h(px(CHIP_HEADER_HEIGHT))
                            .w_full()
                            .min_w_0()
                            .gap(px(8.))
                            .px(px(8.))
                            .text_size(px(TOOL_TEXT_SIZE))
                            .line_height(px(TOOL_LINE_HEIGHT))
                            .child(
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .rounded(px(5.))
                                    .bg(ink(0.08, cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        icon(tool_icon(&tool.call), 12.)
                                            .text_color(colors.text_muted),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(TOOL_LINE_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tint)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(TOOL_LINE_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .truncate()
                                    .text_color(if failed {
                                        danger
                                    } else {
                                        colors.text.opacity(0.85)
                                    })
                                    .child(div().min_w_0().truncate().child(detail)),
                            )
                            .when_some(model, |this, model| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .h(px(18.))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.))
                                        .text_color(text_faint(cx))
                                        .child(model),
                                )
                            })
                            .when(running, |this| {
                                this.child(div().flex_none().child(subagent_spinner(
                                    format!("subagent-spinner-{}", tool.id).into(),
                                    accent(cx),
                                    cx.theme().appearance.is_light(),
                                )))
                            })
                            .child(
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .rounded(px(5.))
                                    .bg(ink(0.06, cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        icon(IconName::AgentArrowUpRight, 11.)
                                            .text_color(colors.text_muted.opacity(0.8)),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn subagent_activity(&self, id: &str, cx: &App) -> Option<String> {
        let subagent = self.session.read(cx).subagent(id)?;
        subagent.entries().iter().rev().find_map(|entry| match entry {
            Entry::Tool(tool) => {
                let (label, detail) = view::tool_chip_content(&tool.call);
                Some(if detail.is_empty() {
                    label.to_string()
                } else {
                    format!("{label} {detail}")
                })
            }
            Entry::Assistant { markdown, .. } => {
                let text = view::single_line(markdown.read(cx).source());
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        })
    }

    fn render_tool_detail(&self, tool: &ToolEntry, cx: &Context<Self>) -> AnyElement {
        let faint = text_faint(cx);
        let show_all = self.full_output.contains(&tool.id);
        let max_lines = if show_all { usize::MAX } else { OUTPUT_MAX_LINES };
        let call_text = view::tool_call_text(&tool.call);
        let invocation = clip_lines(&call_text, CALL_WRAP_COLUMNS, max_lines);
        let output = clip_lines(tool.output.as_deref().unwrap_or(""), usize::MAX, max_lines);
        let output_size = tool.output.as_ref().map_or(0, |output| output.len());
        let diff = tool
            .diff
            .as_ref()
            .map(|diff| self.diff_view(&tool.id, diff, cx));
        let invocation_hidden = invocation.hidden;
        let output_hidden = output.hidden;
        v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when(!invocation.lines.is_empty(), |this| {
                this.child(detail_separator())
                    .child(detail_lines(
                        invocation.lines,
                        invocation_hidden,
                        faint,
                        code_font(cx),
                    ))
                    .when(invocation_hidden > 0, |this| {
                        this.child(
                            self.render_show_full(
                                format!("agent-full-input-{}", tool.id),
                                t!(
                                    "Show full input ({size})",
                                    size = format_bytes(call_text.len())
                                )
                                .to_string(),
                                &tool.id,
                                cx,
                            ),
                        )
                    })
            })
            .map(|this| match diff {
                Some(diff) => this
                    .child(detail_separator())
                    .child(self.render_diff(&diff, cx)),
                None if !output.lines.is_empty() => this
                    .child(detail_separator())
                    .child(detail_lines(
                        output.lines,
                        output_hidden,
                        faint,
                        code_font(cx),
                    ))
                    .when(output_hidden > 0, |this| {
                        this.child(
                            self.render_show_full(
                                format!("agent-full-output-{}", tool.id),
                                t!(
                                    "Show full output ({size})",
                                    size = format_bytes(output_size)
                                )
                                .to_string(),
                                &tool.id,
                                cx,
                            ),
                        )
                    }),
                None => this,
            })
            .into_any_element()
    }

    fn render_show_full(
        &self,
        id: String,
        label: String,
        tool_id: &str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let tool_id = tool_id.to_string();
        let muted = cx.theme().colors().text_muted;
        div()
            .id(SharedString::from(id))
            .h(px(BLOB_AFFORDANCE_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .text_size(px(TOOL_TEXT_SIZE))
            .text_color(text_faint(cx))
            .cursor_pointer()
            .hover(|style| style.text_color(muted))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.full_output.insert(tool_id.clone());
                cx.notify();
            }))
    }

    fn render_new_chat(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let project_name: SharedString = self
            .session
            .read(cx)
            .metadata()
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned().into())
            .unwrap_or_default();
        v_flex()
            .size_full()
            .justify_center()
            .items_center()
            .pt(px(16.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(COMPOSER_WIDTH))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(
                        h_flex().h(px(20.)).px(px(10.)).justify_end().child(
                            Self::footer_label_shell(IconName::AgentFolder, cx)
                                .child(div().min_w_0().truncate().child(project_name)),
                        ),
                    )
                    .children(self.render_first_run_setup_prompt(cx))
                    .child(self.render_pill(COMPOSER_RADIUS, window, cx))
                    .child(
                        h_flex()
                            .h(px(24.))
                            .px(px(10.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .children(self.render_agent_update(cx)),
                            )
                            .children(self.render_move_to_panel(cx)),
                    ),
            )
            .into_any_element()
    }
}

pub(crate) fn code_font(cx: &App) -> Font {
    ThemeSettings::get_global(cx).buffer_font.clone()
}

fn code_text_style(cx: &App) -> TextStyleRefinement {
    let font = code_font(cx);
    TextStyleRefinement {
        font_family: Some(font.family),
        font_features: Some(font.features),
        font_fallbacks: font.fallbacks,
        font_weight: Some(font.weight),
        font_style: Some(font.style),
        ..Default::default()
    }
}

fn render_diagram(diagram: mermaid::Diagram, view: WeakEntity<ChatView>) -> AnyElement {
    let mermaid::Diagram::Ready {
        image,
        width,
        height,
    } = diagram
    else {
        return gpui::Empty.into_any_element();
    };
    div()
        .id(SharedString::from(format!("agent-diagram-{}", image.id())))
        .w_full()
        .max_w(px(width))
        .mx_auto()
        .max_h(px(DIAGRAM_MAX_HEIGHT))
        .aspect_ratio(width / height.max(1.))
        .cursor_pointer()
        .child(
            img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Contain),
        )
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let image = image.clone();
            view.update(cx, |this, cx| this.open_image_data(image, window, cx))
                .ok();
        })
        .into_any_element()
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    }
}

fn subagent_title(call: &ToolCall) -> SharedString {
    let (name, input) = match call {
        ToolCall::Unknown { name, input } => (name.as_str(), input.as_ref()),
        ToolCall::Mcp { tool, input, .. } => (tool.as_str(), input.as_ref()),
        _ => return t!("Subagent"),
    };
    let candidates = [
        Some(name),
        input.and_then(|input| input.get("description")?.as_str()),
        input.and_then(|input| input.get("prompt")?.as_str()),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(|text| view::single_line(text.strip_prefix("Agent").unwrap_or(text)))
        .map(|text| text.trim_start_matches(':').trim().to_string())
        .find(|text| !text.is_empty())
        .map_or_else(|| t!("Subagent"), Into::into)
}

fn icon(name: IconName, size: f32) -> Svg {
    svg().path(name.path()).size(px(size)).flex_none()
}

enum CopySource {
    Text(SharedString),
    Messages(Vec<usize>),
}

struct SaveTarget {
    entry: usize,
    source: CopySource,
    from_agent: bool,
}

impl CopySource {
    fn text(&self, chat: &ChatView, cx: &App) -> String {
        match self {
            CopySource::Text(text) => text.to_string(),
            CopySource::Messages(indices) => {
                let entries = chat.entries(cx);
                indices
                    .iter()
                    .filter_map(|index| match entries.get(*index) {
                        Some(Entry::Assistant { markdown, .. }) => {
                            Some(markdown.read(cx).source().to_string())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TranscriptRow {
    ToolGroup,
    Other,
}

fn top_gap(previous: TranscriptRow, current: TranscriptRow) -> f32 {
    if previous == TranscriptRow::ToolGroup || current == TranscriptRow::ToolGroup {
        SPACE_MD
    } else {
        SPACE_SM
    }
}

fn shimmer_amount(x: f32, phase: f32) -> f32 {
    let primary_center = -2.5 + phase.clamp(0., 1.) * 6.;
    (-2..=2)
        .map(|copy| primary_center + copy as f32 * 3.)
        .map(|center| (1. - (x - center).abs() / TOOL_SHIMMER_HALF_WIDTH).clamp(0., 1.))
        .fold(0., f32::max)
}

fn shimmer_overlay(text: SharedString, phase: f32, base: Hsla, peak: Hsla) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let font = window.text_style().font();
            let run = |color: Hsla| TextRun {
                len: text.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text_system = window.text_system();
            let probe =
                text_system.shape_line(text.clone(), px(TOOL_TEXT_SIZE), &[run(peak)], None);
            let text_width = f32::from(probe.width()).min(f32::from(bounds.size.width));
            let strip_count = (text_width / TOOL_SHIMMER_STRIP_WIDTH).ceil() as usize;
            let mut strips = Vec::with_capacity(strip_count);
            for strip in 0..strip_count {
                let left = strip as f32 * TOOL_SHIMMER_STRIP_WIDTH;
                let right = ((strip + 1) as f32 * TOOL_SHIMMER_STRIP_WIDTH).min(text_width);
                let x = (left + right) * 0.5 / text_width.max(1.);
                let amount = shimmer_amount(x, phase);
                if amount <= 0.001 {
                    continue;
                }
                let line = text_system.shape_line(
                    text.clone(),
                    px(TOOL_TEXT_SIZE),
                    &[run(mix(base, peak, amount))],
                    None,
                );
                strips.push((left, right, line));
            }
            strips
        },
        move |bounds, strips, window, cx| {
            for (left, right, line) in strips {
                let mask = ContentMask {
                    bounds: Bounds {
                        origin: point(bounds.origin.x + px(left), bounds.origin.y),
                        size: size(px(right - left), bounds.size.height),
                    },
                };
                window.with_content_mask(Some(mask), |window| {
                    line.paint(
                        bounds.origin,
                        px(TOOL_LINE_HEIGHT),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .log_err();
                });
            }
        },
    )
    .absolute()
    .inset_0()
}

fn shimmer_title(text: SharedString, id: ElementId, base: Hsla, peak: Hsla) -> AnyElement {
    div()
        .relative()
        .h_full()
        .min_w_0()
        .flex_1()
        .overflow_hidden()
        .child(text.clone())
        .with_animation(
            id,
            Animation::new(GROUP_SHIMMER).repeat(),
            move |title, phase| title.child(shimmer_overlay(text.clone(), phase, base, peak)),
        )
        .into_any_element()
}

fn activity_ribbon(path: &mut PathBuilder, points: &[Point<Pixels>]) {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let mut left = Vec::with_capacity(points.len());
    let mut right = Vec::with_capacity(points.len());
    for (position, current) in points.iter().enumerate() {
        let previous = points.get(position.wrapping_sub(1)).unwrap_or(first);
        let next = points.get(position + 1).unwrap_or(last);
        let dx = f32::from(next.x - previous.x);
        let dy = f32::from(next.y - previous.y);
        let length = dx.hypot(dy).max(0.0001);
        let normal = point(px(-dy / length * 0.5), px(dx / length * 0.5));
        left.push(*current + normal);
        right.push(*current - normal);
    }
    let Some(start) = left.first() else {
        return;
    };
    path.move_to(*start);
    for corner in left.iter().skip(1).chain(right.iter().rev()) {
        path.line_to(*corner);
    }
    path.close();
}

fn activity_branch_points() -> Vec<Point<f32>> {
    let mut points: Vec<Point<f32>> = (0..=24)
        .map(|step| {
            let t = step as f32 / 24.;
            point(
                TREE_BEND_RADIUS * t * t,
                TREE_BEND_RADIUS * (2. * t - t * t),
            )
        })
        .collect();
    points.push(point(TREE_BRANCH_END_X - TREE_TRUNK_X, TREE_BEND_RADIUS));
    points
}

fn activity_rail(
    icon_name: IconName,
    tint: Hsla,
    continues: bool,
    color: Hsla,
) -> impl IntoElement {
    div()
        .relative()
        .w(px(TREE_GUTTER))
        .flex_none()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let x = bounds.origin.x + px(TREE_TRUNK_X);
                    let bend_y = bounds.origin.y + px(TREE_ROW_HEIGHT / 2. - TREE_BEND_RADIUS);
                    let bottom = if continues { bounds.bottom() } else { bend_y };
                    let mut tree = PathBuilder::fill().with_style(PathStyle::Fill(
                        FillOptions::default().with_fill_rule(FillRule::NonZero),
                    ));
                    activity_ribbon(&mut tree, &[point(x, bounds.origin.y), point(x, bottom)]);
                    let branch: Vec<Point<Pixels>> = activity_branch_points()
                        .into_iter()
                        .map(|offset| point(x + px(offset.x), bend_y + px(offset.y)))
                        .collect();
                    activity_ribbon(&mut tree, &branch);
                    if let Ok(path) = tree.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            icon(icon_name, TREE_ICON_SIZE)
                .absolute()
                .left(px(TREE_ICON_LEFT))
                .top(px(TREE_ROW_HEIGHT / 2. - TREE_ICON_SIZE / 2.))
                .text_color(tint),
        )
}

fn detail_separator() -> impl IntoElement {
    div().h(px(DETAIL_SEPARATOR)).flex_none()
}

fn detail_lines(
    lines: Vec<String>,
    hidden: usize,
    color: Hsla,
    font: Font,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .py(px(6.))
        .font(font)
        .text_size(px(TOOL_TEXT_SIZE))
        .children(lines.into_iter().map(move |line| {
            div()
                .h(px(OUTPUT_LINE_HEIGHT))
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .text_color(color)
                .child(div().w_full().min_w_0().truncate().child(line))
        }))
        .when(hidden > 0, |this| {
            this.child(
                div()
                    .h(px(OUTPUT_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .text_size(px(TOOL_TEXT_SIZE))
                    .text_color(color)
                    .child(t!("… {count} more lines", count = hidden)),
            )
        })
}

#[derive(Debug, PartialEq)]
struct ClippedLines {
    lines: Vec<String>,
    hidden: usize,
}

fn wrapped_line_count(line: &str, columns: usize) -> usize {
    line.chars().count().div_ceil(columns).max(1)
}

fn clip_lines(text: &str, columns: usize, max_lines: usize) -> ClippedLines {
    let mut lines = Vec::new();
    let mut hidden = 0;
    for line in text.trim_end().lines() {
        if lines.len() >= max_lines {
            hidden += wrapped_line_count(line, columns);
            continue;
        }
        let mut rest = line;
        loop {
            let split = rest
                .char_indices()
                .nth(columns)
                .map_or(rest.len(), |(index, _)| index);
            let (chunk, tail) = rest.split_at(split);
            lines.push(chunk.to_string());
            rest = tail;
            if rest.is_empty() {
                break;
            }
            if lines.len() >= max_lines {
                hidden += wrapped_line_count(rest, columns);
                break;
            }
        }
    }
    ClippedLines { lines, hidden }
}

fn plain_code_block_renderer() -> CodeBlockRenderer {
    CodeBlockRenderer::Custom {
        render: Arc::new(|_, _, _, _, _, _| div().w_full()),
        transform: None,
        hide_body: None,
    }
}

fn spinner_opacity(t: f32) -> f32 {
    let t = t.rem_euclid(1.);
    if t < 0.45 {
        1. + (SUBAGENT_SPINNER_DIM - 1.) * (t / 0.45)
    } else if t < 0.92 {
        SUBAGENT_SPINNER_DIM
    } else {
        SUBAGENT_SPINNER_DIM + (1. - SUBAGENT_SPINNER_DIM) * ((t - 0.92) / 0.08)
    }
}

fn subagent_spinner(id: SharedString, accent: Hsla, is_light: bool) -> impl IntoElement {
    const RING: [[usize; 2]; 3] = [[0, 1], [5, 2], [4, 3]];
    let mut light = accent;
    let mut deep = accent;
    if is_light {
        light.l = (light.l + 0.11).min(0.76);
        light.s *= 0.78;
        deep.l = (deep.l - 0.09).max(0.22);
    } else {
        light.l = (light.l + 0.14).min(0.9);
        light.s *= 0.72;
        deep.l = (deep.l - 0.08).max(0.22);
    }
    let tints = [light, accent, deep];
    let cell = SUBAGENT_SPINNER_CELL;
    v_flex()
        .flex_none()
        .gap(px(cell / 2.))
        .children(tints.into_iter().enumerate().map(move |(row, tint)| {
            let id = id.clone();
            h_flex()
                .gap(px(cell / 2.))
                .children((0..2).map(move |column| {
                    let phase = RING[row][column] as f32 / 6.;
                    div()
                        .size(px(cell))
                        .rounded(px(cell / 2.))
                        .bg(tint)
                        .with_animation(
                            ElementId::Name(format!("{id}-{row}-{column}").into()),
                            Animation::new(SUBAGENT_SPINNER_PERIOD).repeat(),
                            move |cell, delta| cell.opacity(spinner_opacity(delta + phase)),
                        )
                }))
        }))
}

fn tool_icon(call: &ToolCall) -> IconName {
    match call {
        ToolCall::Exec { .. } => IconName::AgentTerminal,
        ToolCall::ReadFile { .. } | ToolCall::ApplyPatch { .. } => IconName::AgentDocument,
        ToolCall::WriteFile { .. } => IconName::AgentDocumentAdd,
        ToolCall::EditFile { .. } => IconName::AgentPen,
        ToolCall::Search { .. } => IconName::AgentMagnifer,
        ToolCall::Glob { .. } => IconName::AgentFolderWithFiles,
        ToolCall::WebFetch { .. } | ToolCall::WebSearch { .. } => IconName::AgentGlobal,
        ToolCall::Todo { .. } => IconName::AgentChecklist,
        call if call.is_subagent_spawn() => IconName::AgentBot,
        ToolCall::Unknown { name, .. } if name == "Wait for agents" => IconName::AgentBot,
        ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => IconName::AgentWidget,
    }
}

#[derive(Clone, PartialEq)]
struct Turn {
    user: Option<usize>,
    items: Vec<usize>,
}

fn group_turns(entries: &[Entry]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::User { .. } => turns.push(Turn {
                user: Some(index),
                items: Vec::new(),
            }),
            _ => match turns.last_mut() {
                Some(turn) => turn.items.push(index),
                None => turns.push(Turn {
                    user: None,
                    items: vec![index],
                }),
            },
        }
    }
    turns
}

fn column(content: impl IntoElement, gutter: f32) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_center()
        .px(px(gutter))
        .child(div().w_full().max_w(px(CONTENT_WIDTH)).min_w_0().child(content))
}

impl ChatView {
    fn key_context(&self) -> KeyContext {
        let mut context = KeyContext::default();
        context.add("AgentChat");
        context
    }

    fn gutter(&self) -> f32 {
        if self.docked { SPACE_LG } else { SIDE_GUTTER }
    }

    fn first_row_inset(&self) -> f32 {
        if self.subagent.is_some() {
            SPACE_LG
        } else {
            SPACE_LG + FIRST_ROW_BREATHING_ROOM
        }
    }

    fn compare_prompt_for_turn(&self, turn_index: usize, cx: &App) -> Option<Prompt> {
        if self.subagent.is_some() {
            return None;
        }
        let user = self.turns.get(turn_index)?.user?;
        let Entry::User {
            text,
            attachments,
            skills,
            ..
        } = self.entries(cx).get(user)?
        else {
            return None;
        };
        Some(Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
            title_hint: None,
        })
    }

    fn render_compare_tool(&self, tool: &ToolEntry, cx: &Context<Self>) -> AnyElement {
        let (label, detail) = view::tool_chip_content(&tool.call);
        let muted = cx.theme().colors().text_muted;
        let status = match tool.status {
            ToolStatus::Running => t!("Running"),
            ToolStatus::Completed => t!("Done"),
            ToolStatus::Failed => t!("Failed"),
            ToolStatus::Canceled => t!("Stopped"),
        };
        h_flex()
            .w_full()
            .gap(px(SPACE_SM))
            .p(px(8.))
            .rounded(px(6.))
            .bg(wash(0.04, cx))
            .child(icon(tool_icon(&tool.call), 14.).text_color(muted))
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(div().text_size(ui(12.)).child(label))
                    .when(!detail.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(ui(11.))
                                .text_color(text_faint(cx))
                                .child(detail),
                        )
                    }),
            )
            .child(div().text_size(ui(11.)).text_color(muted).child(status))
            .into_any_element()
    }

    fn render_compare_turn(
        &mut self,
        column_id: &str,
        turn_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(turn) = self
            .compare_turns
            .get(column_id)
            .and_then(|turns| turns.get(turn_index))
            .cloned()
        else {
            return div().into_any_element();
        };
        let Some(column) = self.session.read(cx).column(column_id) else {
            return div().into_any_element();
        };
        let entries = column.entries();
        let mut body = v_flex().w_full().gap(px(SPACE_SM)).pb(px(SPACE_LG));
        if let Some(index) = turn.user
            && let Some(Entry::User { text, .. }) = entries.get(index)
        {
            body = body.child(
                div()
                    .w_full()
                    .rounded(px(8.))
                    .bg(wash(0.06, cx))
                    .p(px(10.))
                    .text_size(ui(13.))
                    .child(text.to_string()),
            );
        }
        for index in turn.items {
            let Some(entry) = entries.get(index) else {
                continue;
            };
            body = match entry {
                Entry::Assistant { markdown, .. } => body.child(
                    MarkdownElement::new(markdown.clone(), Self::message_style(window, cx))
                        .code_block_renderer(plain_code_block_renderer()),
                ),
                Entry::Thinking(markdown) => body.child(
                    MarkdownElement::new(markdown.clone(), Self::thought_style(window, cx))
                        .code_block_renderer(plain_code_block_renderer()),
                ),
                Entry::Tool(tool) => body.child(self.render_compare_tool(tool, cx)),
                Entry::Notice { text, is_error } => body.child(
                    div()
                        .w_full()
                        .text_size(ui(12.))
                        .text_color(if *is_error {
                            cx.theme().status().error
                        } else {
                            cx.theme().colors().text_muted
                        })
                        .child(text.to_string()),
                ),
                Entry::Image { path } => body.child(
                    div()
                        .text_size(ui(11.))
                        .text_color(text_faint(cx))
                        .child(path.to_string_lossy().into_owned()),
                ),
                Entry::User { .. } => body,
            };
        }
        body.into_any_element()
    }

    fn render_compare_body(&self, column: &CompareColumn, cx: &Context<Self>) -> impl IntoElement {
        let id = column.id().to_string();
        let state = self.compare_lists.get(&id).cloned().unwrap_or_else(|| {
            let list = ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW));
            list.set_follow_mode(FollowMode::Tail);
            list
        });
        list(
            state,
            cx.processor(move |this, turn_index, window, cx| {
                this.render_compare_turn(&id, turn_index, window, cx)
            }),
        )
        .size_full()
    }

    fn render_compare_columns(&self, cx: &Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let any_working = session.columns().iter().any(|column| column.working());
        let all_finished = session.columns().iter().all(|column| !column.working());
        let mut row = h_flex()
            .w_full()
            .h_full()
            .min_h_0()
            .items_start()
            .gap(px(SPACE_LG))
            .px(px(self.gutter()));
        for (index, column) in session.columns().iter().enumerate() {
            let input_tokens = column
                .turn_usages()
                .iter()
                .map(|usage| usage.input_tokens)
                .sum::<u64>();
            let output_tokens = column
                .turn_usages()
                .iter()
                .map(|usage| usage.output_tokens)
                .sum::<u64>();
            let status = if column.working() {
                t!("Running…")
            } else {
                match column.status() {
                    Some(DoneStatus::Completed) => t!("Done"),
                    Some(DoneStatus::Errored) => t!("Failed"),
                    Some(DoneStatus::Interrupted) => t!("Stopped"),
                    None => t!("No result yet"),
                }
            };
            let header = v_flex()
                .w_full()
                .gap(px(2.))
                .pb(px(SPACE_SM))
                .border_b_1()
                .border_color(hairline(0.12, cx))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .gap(px(SPACE_SM))
                        .child(
                            div()
                                .text_size(ui(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(column.label().clone()),
                        )
                        .child(
                            div()
                                .text_size(ui(11.))
                                .text_color(text_faint(cx))
                                .child(status),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(SPACE_SM))
                        .text_size(ui(11.))
                        .text_color(text_faint(cx))
                        .child(t!("Tokens"))
                        .child(t!(
                            "{input} in / {output} out",
                            input = with_separators(input_tokens),
                            output = with_separators(output_tokens)
                        )),
                )
                .when_some(column.model(), |this, model| {
                    this.child(
                        div()
                            .text_size(ui(11.))
                            .text_color(text_faint(cx))
                            .child(model.clone()),
                    )
                });
            row = row.child(
                v_flex()
                    .id(("compare-column", index))
                    .h_full()
                    .min_h_0()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(hairline(0.12, cx))
                    .p(px(SPACE_MD))
                    .gap(px(SPACE_SM))
                    .child(header)
                    .child(self.render_compare_body(column, cx)),
            );
        }
        v_flex()
            .w_full()
            .h_full()
            .min_h_0()
            .gap(px(SPACE_SM))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .px(px(self.gutter()))
                    .child(
                        div()
                            .text_size(ui(12.))
                            .text_color(text_faint(cx))
                            .child(t!("Compare agents")),
                    )
                    .when(any_working, |this| {
                        this.child(
                            div()
                                .id("stop-comparison")
                                .text_size(ui(12.))
                                .text_color(cx.theme().status().error)
                                .cursor_pointer()
                                .child(t!("Stop comparison"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session
                                        .update(cx, |session, cx| session.stop_columns(cx));
                                })),
                        )
                    })
                    .when(all_finished && !any_working, |this| {
                        this.child(
                            div()
                                .text_size(ui(12.))
                                .text_color(text_faint(cx))
                                .child(t!("All agents finished")),
                        )
                    }),
            )
            .child(row)
    }

    fn render_transcript(&self, cx: &Context<Self>) -> impl IntoElement {
        let container = self.container_bounds.clone();
        let mut root = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                canvas(
                    move |bounds, _, _| container.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        if self.subagent.is_none() && !self.session.read(cx).columns().is_empty() {
            return root.child(self.render_compare_columns(cx));
        }
        root = root.child(
            list(
                self.list.clone(),
                cx.processor(|this, turn_index, window, cx| {
                    this.render_turn(turn_index, window, cx)
                }),
            )
            .size_full(),
        );
        root.when(self.show_scroll_button, |this| {
            this.child(self.render_scroll_button(cx))
        })
        .children(self.render_outline(cx))
        .children(self.render_timeline(cx))
    }

    fn render_subagent(&self, cx: &Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .key_context("AgentChat")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .when(self.side_pane.is_none(), |root| {
                root.bg(cx.theme().colors().editor_background)
            })
            .child(self.track_root_bounds())
            .children(self.render_lightbox(cx))
            .children(self.render_link_menu());
        if self.entries(cx).is_empty() {
            let message = if self.is_working(cx) {
                t!("Waiting for the subagent…")
            } else {
                t!("This subagent has no recorded activity.")
            };
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui(13.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(message),
            );
        }
        root.child(self.render_with_side_pane(self.render_transcript(cx).into_any_element(), cx))
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.painted_turns.borrow_mut().clear();
        self.ensure_background_tick(cx);
        self.update_scroll_state();
        self.request_visible_diagrams(cx);
        self.refresh_path_links(cx);
        self.observe_todo(cx);
        if self.subagent.is_none()
            && window.is_window_active()
            && self.session.read(cx).metadata().unseen
        {
            let session = self.session.clone();
            cx.defer(move |cx| session.update(cx, |session, cx| session.mark_seen(cx)));
        }
        if self.subagent.is_some() {
            return self.render_subagent(cx).into_any_element();
        }
        let session = self.session.read(cx);
        let is_new_chat = session.entries().is_empty() && !session.is_working();
        let pending = session
            .pending_questions()
            .first()
            .map(|pending| pending.id().to_string());
        let drop_highlight = cx.theme().colors().drop_target_background;
        let root = v_flex()
            .key_context(self.key_context())
            .relative()
            .size_full()
            .when(self.side_pane.is_none(), |root| {
                root.bg(cx.theme().colors().editor_background)
            })
            .child(self.track_root_bounds())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_highlight))
            .drag_over::<DraggedSelection>(move |style, _, _, _| style.bg(drop_highlight))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_external_paths(paths, window, cx)
            }))
            .on_drop(cx.listener(|this, selection: &DraggedSelection, window, cx| {
                let paths = this.selection_paths(selection, cx);
                this.drop_paths(paths, window, cx)
            }))
            .children(self.render_lightbox(cx))
            .children(self.render_link_menu())
            .on_action(cx.listener(Self::send))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::submit_answer))
            .on_action(cx.listener(Self::select_previous_command))
            .on_action(cx.listener(Self::select_next_command))
            .on_action(cx.listener(Self::accept_command))
            .on_action(cx.listener(Self::dismiss_commands))
            .on_action(cx.listener(Self::toggle_dictation))
            .on_action(cx.listener(Self::rename_chat))
            .on_action(cx.listener(Self::move_to_panel))
            .on_action(cx.listener(Self::move_to_tab))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                this.dictation_key_up(event, cx)
            }));
        if is_new_chat {
            let new_chat = self.render_new_chat(window, cx).into_any_element();
            return root
                .child(self.render_with_side_pane(new_chat, cx))
                .into_any_element();
        }
        let composer_area = match pending.and_then(|id| {
            self.session
                .read(cx)
                .pending_questions()
                .iter()
                .find(|pending| pending.id() == id)
                .map(|pending| self.render_question_panel(pending, cx))
        }) {
            Some(panel) => panel,
            None => self.render_pill(DOCKED_COMPOSER_RADIUS, window, cx),
        };
        let chat = v_flex()
            .size_full()
            .child(self.render_transcript(cx))
            .child(
                h_flex().w_full().justify_center().child(
                    v_flex()
                        .w_full()
                        .max_w(px(COMPOSER_WIDTH))
                        .px(px(16.))
                        .pb(px(8.))
                        .children(self.render_first_run_setup_prompt(cx))
                        .child(self.render_status_strip(cx))
                        .children(self.render_todo_panel(cx))
                        .children(self.render_queue_panel(cx))
                        .child(composer_area)
                        .child(div().pt(px(8.)).child(self.render_footer(cx))),
                ),
            );
        root.child(self.render_with_side_pane(chat.into_any_element(), cx))
            .into_any_element()
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.subagent.is_some() {
            return self.focus_handle.clone();
        }
        if !self.session.read(cx).pending_questions().is_empty() {
            return self.question_focus.clone();
        }
        self.composer.focus_handle(cx)
    }
}

impl EventEmitter<ItemEvent> for ChatView {}

impl Item for ChatView {
    type Event = ItemEvent;

    fn tab_content(&self, params: TabContentParams, _: &Window, cx: &App) -> AnyElement {
        let session = self.session.read(cx);
        let needs_input = self.subagent.is_none() && !session.pending_questions().is_empty();
        let is_working = self.is_working(cx);
        let renaming = self.rename_editor.is_some();
        let this = self.this.clone();
        h_flex()
            .gap_1()
            // A background tab's chat isn't rendered, so the tab itself receives the rename.
            .when(!params.selected, |this| {
                this.track_focus(&Focusable::focus_handle(self, cx))
            })
            .on_action({
                let this = this.clone();
                move |action: &RenameChat, window, cx| {
                    this.update(cx, |this, cx| this.rename_chat(action, window, cx))
                        .ok();
                }
            })
            .on_action({
                let this = this.clone();
                move |action: &MoveChatToPanel, window, cx| {
                    this.update(cx, |this, cx| this.move_to_panel(action, window, cx))
                        .ok();
                }
            })
            .on_action(move |action: &MoveChatToTab, window, cx| {
                this.update(cx, |this, cx| this.move_to_tab(action, window, cx))
                    .ok();
            })
            .child(
                div()
                    .relative()
                    .child(
                        Label::new(self.title(cx))
                            .single_line()
                            .color(params.text_color())
                            .when(renaming, |this| this.alpha(0.)),
                    )
                    .when_some(self.rename_editor.clone(), |this, editor| {
                        let confirm = self.this.clone();
                        let cancel = self.this.clone();
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .child(editor)
                                .on_action(move |_: &menu::Confirm, window, cx| {
                                    confirm
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(true, window, cx)
                                        })
                                        .ok();
                                })
                                .on_action(move |_: &menu::Cancel, window, cx| {
                                    cancel
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(false, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    }),
            )
            .when(needs_input, |this| {
                this.child(
                    Icon::new(IconName::AgentChatRoundLine)
                        .size(IconSize::XSmall)
                        .color(Color::Accent),
                )
            })
            .when(!needs_input && is_working, |this| {
                this.child(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::XSmall)
                        .color(Color::Muted)
                        .with_rotate_animation(2),
                )
            })
            .into_any_element()
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        self.title(cx)
    }

    fn tab_extra_context_menu_actions(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<(SharedString, Box<dyn gpui::Action>)> {
        if self.subagent.is_some() {
            return Vec::new();
        }
        let move_action: (SharedString, Box<dyn gpui::Action>) = if self.docked {
            (t!("Open in Tab"), Box::new(MoveChatToTab))
        } else {
            (t!("Move to Side Panel"), Box::new(MoveChatToPanel))
        };
        vec![(t!("Rename"), Box::new(RenameChat)), move_action]
    }

    fn tab_icon(&self, _: &Window, cx: &App) -> Option<Icon> {
        if self.subagent.is_some() {
            return Some(Icon::new(IconName::AgentBot));
        }
        Some(agent_icon(self.session.read(cx).kind()))
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let kind = self.session.read(cx).kind();
        let kind = if self.subagent.is_some() {
            t!("Subagent")
        } else {
            kind.label().into()
        };
        Some(format!("{kind} · {}", self.title(cx)).into())
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn show_toolbar(&self) -> bool {
        true
    }

    fn handle_drop(
        &self,
        active_pane: &workspace::Pane,
        dropped: &dyn std::any::Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.subagent.is_some() {
            return false;
        }
        let paths = self.dropped_paths(dropped, cx);
        let has_image = paths
            .iter()
            .any(|path| attachments::is_attachable_image(path));
        // Drops on a pane edge split the pane, unless they carry an image to attach.
        if paths.is_empty() || (active_pane.drag_split_direction().is_some() && !has_image) {
            return false;
        }
        // The pane calls this while it is already updating the chat.
        let this = self.this.clone();
        window.defer(cx, move |window, cx| {
            this.update(cx, |chat, cx| chat.drop_paths(paths, window, cx))
                .log_err();
        });
        true
    }

    fn claims_drop(&self, dragged: &dyn std::any::Any, cx: &App) -> bool {
        self.subagent.is_none()
            && self
                .dropped_paths(dragged, cx)
                .iter()
                .any(|path| attachments::is_attachable_image(path))
    }

    fn as_searchable(
        &self,
        handle: &Entity<Self>,
        _: &App,
    ) -> Option<Box<dyn workspace::searchable::SearchableItemHandle>> {
        Some(Box::new(handle.clone()))
    }
}

impl EventEmitter<workspace::searchable::SearchEvent> for ChatView {}

#[cfg(test)]
mod tests {
    use super::composer_refs::DigestRef;
    use super::*;
    use crate::{
        AcceptCommand, AgentKind, DismissCommands, SelectNextCommand, SelectPreviousCommand,
        session::tests::{add_test_columns, feed_events, new_store, run_until},
    };
    use agent_harness::{AgentEvent, SlashCommand};
    use gpui::{KeyBinding, TestAppContext, UpdateGlobal as _, VisualTestContext};
    use project::FakeFs;

    fn bind_composer_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let composer = Some("AgentComposer > Editor");
            let menu = Some("AgentComposer && command_menu > Editor");
            cx.bind_keys([
                KeyBinding::new("enter", Send, composer),
                KeyBinding::new("up", SelectPreviousCommand, menu),
                KeyBinding::new("down", SelectNextCommand, menu),
                KeyBinding::new("enter", AcceptCommand, menu),
                KeyBinding::new("escape", DismissCommands, menu),
            ]);
        });
    }

    fn composer_text(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> String {
        view.read_with(cx, |view, cx| view.composer.read(cx).text(cx))
    }

    #[test]
    fn clip_lines_wraps_only_the_visible_lines_and_counts_the_rest() {
        let text = format!("{}\nshort\n\n{}\n\n  \n", "a".repeat(25), "b".repeat(21));
        assert_eq!(
            clip_lines(&text, 10, 4),
            ClippedLines {
                lines: vec!["a".repeat(10), "a".repeat(10), "a".repeat(5), "short".into()],
                hidden: 4,
            }
        );
        assert_eq!(
            clip_lines(&text, 10, 2),
            ClippedLines {
                lines: vec!["a".repeat(10), "a".repeat(10)],
                hidden: 6,
            }
        );
        assert_eq!(clip_lines(&text, 10, usize::MAX).hidden, 0);
        assert_eq!(clip_lines("é".repeat(3).as_str(), 2, 1).lines, ["éé"]);
        assert_eq!(clip_lines("one\ntwo", usize::MAX, 1).hidden, 1);
        assert!(clip_lines(" \n\n", 10, 4).lines.is_empty());
    }

    fn matches(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, cx| {
            view.completion_names(cx)
        })
    }

    #[gpui::test]
    async fn deepseek_chat_offers_first_run_setup_until_dismissed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let agent_chat = content.agent_chat.get_or_insert_default();
                    agent_chat.deepseek_api_key = None;
                    agent_chat.first_run_setup_seen = None;
                })
            });
        });
        let has_key = cx.update(|cx| AgentChatSettings::get_global(cx).has_deepseek_api_key());
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::DeepSeek, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        cx.run_until_parked();
        let expected = (!has_key).then_some(AgentKind::DeepSeek);
        assert_eq!(
            chat.read_with(cx, |chat, _| chat.first_run_setup_prompt),
            expected
        );
        if !has_key {
            chat.update(cx, |chat, cx| chat.dismiss_first_run_setup(cx));
            assert_eq!(
                chat.read_with(cx, |chat, _| chat.first_run_setup_prompt),
                None
            );
        }
    }

    #[gpui::test]
    async fn spawn_rows_open_the_subagent_in_the_side_pane(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        crate::session::tests::feed_subagent(&session, cx);
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        let open = |cx: &mut VisualTestContext| {
            chat.update_in(cx, |chat, window, cx| {
                let call = ToolCall::Unknown {
                    name: "Agent: scan the repo".into(),
                    input: None,
                };
                chat.open_subagent("spawn-1".into(), &call, window, cx)
            });
            cx.run_until_parked();
        };
        open(cx);
        open(cx);
        let tab_count = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.items_of_type::<ChatView>(cx).count()
            })
        };
        assert_eq!(
            tab_count(cx),
            1,
            "the subagent opens beside the chat, not in a tab"
        );
        chat.read_with(cx, |chat, cx| {
            let Some(side_pane::SidePaneContent::Subagent { view, .. }) = chat.side_pane_content()
            else {
                panic!("expected the subagent in the side pane");
            };
            let view = view.read(cx);
            assert_eq!(view.title(cx), "scan the repo");
            assert_eq!(view.entries(cx).len(), 3);
        });

        chat.update_in(cx, |chat, window, cx| {
            chat.move_side_pane_to_tab(window, cx)
        });
        cx.run_until_parked();
        open(cx);
        chat.update_in(cx, |chat, window, cx| {
            chat.move_side_pane_to_tab(window, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            tab_count(cx),
            2,
            "moving to a tab twice reuses the subagent tab"
        );
        assert!(chat.read_with(cx, |chat, _| chat.side_pane_content().is_none()));
        let subagent_view = workspace
            .read_with(cx, |workspace, cx| {
                workspace
                    .items_of_type::<ChatView>(cx)
                    .find(|view| view.read(cx).is_subagent())
            })
            .expect("subagent tab");
        subagent_view.read_with(cx, |view, cx| {
            assert_eq!(view.title(cx), "scan the repo");
            assert_eq!(view.entries(cx).len(), 3);
        });
    }

    #[gpui::test]
    async fn compare_columns_draw_as_separate_lists(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        add_test_columns(&session, cx);
        cx.run_until_parked();
        chat.read_with(cx, |chat, _| {
            assert_eq!(chat.compare_turns.len(), 2);
            assert_eq!(chat.compare_lists.len(), 2);
            assert!(
                chat.compare_turns
                    .values()
                    .all(|turns| turns.len() == 1 && turns[0].items.len() == 1)
            );
        });
        cx.update(|window, cx| {
            drop(window.draw(cx));
        });
    }

    #[gpui::test]
    async fn pane_keeps_focus_while_the_agent_streams(cx: &mut TestAppContext) {
        use agent_harness::AgentEvent;
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        crate::session::tests::feed_events(
            &session,
            vec![AgentEvent::TextDelta { text: "First reply with some words.".into() }],
            cx,
        );
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        draw(cx);
        let focus_targets: Vec<(&str, FocusHandle)> = cx.update(|_, cx| {
            let markdown = chat.read(cx).entries(cx).iter().find_map(|entry| match entry {
                Entry::Assistant { markdown, .. } => Some(markdown.focus_handle(cx)),
                _ => None,
            });
            [("composer", Some(chat.read(cx).composer.focus_handle(cx))), ("reply", markdown)]
                .into_iter()
                .filter_map(|(name, handle)| Some((name, handle?)))
                .collect()
        });
        for (name, target) in focus_targets {
            cx.update(|window, cx| window.focus(&target, cx));
            draw(cx);
            let mut lost = Vec::new();
            for step in 0..40 {
                let events = match step % 5 {
                    0 => vec![AgentEvent::ReasoningDelta { text: format!("thinking {step} ") }],
                    1 => vec![AgentEvent::ToolCall {
                        id: format!("tool-{step}"),
                        call: ToolCall::Unknown { name: "Bash".into(), input: None },
                    }],
                    2 => vec![AgentEvent::ToolResult {
                        id: format!("tool-{}", step - 1),
                        is_error: false,
                        output: Some("ok".into()),
                        diff: None,
                    }],
                    3 => vec![AgentEvent::TextDelta { text: format!("more text {step} ") }],
                    _ => vec![AgentEvent::AssistantMessageCompleted { assistant_message_id: String::new() }],
                };
                crate::session::tests::feed_events(&session, events, cx);
                draw(cx);
                let focused = cx.update(|window, cx| pane.read(cx).has_focus(window, cx));
                if !focused {
                    lost.push(step);
                }
            }
            assert!(lost.is_empty(), "pane lost focus ({name} focused) at steps {lost:?}");
        }
    }

    #[gpui::test]
    async fn generated_images_reserve_their_height_before_they_load(cx: &mut TestAppContext) {
        use agent_harness::AgentEvent;
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let picture = directory.path().join("picture.png");
        image::RgbImage::new(1024, 768).save(&picture).expect("write png");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        cx.run_until_parked();
        crate::session::tests::feed_events(
            &session,
            vec![AgentEvent::GeneratedImage {
                id: "image".into(),
                path: picture.to_string_lossy().into_owned(),
                name: "picture.png".into(),
                mime_type: "image/png".into(),
            }],
            cx,
        );
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let turn_height = chat.read_with(cx, |chat, _| {
            chat.list.bounds_for_item(0).map(|bounds| bounds.size.height)
        });
        assert!(turn_height.is_some_and(|height| height >= px(384.)), "{turn_height:?}");
    }

    #[gpui::test]
    async fn chats_rename_from_their_tab_whether_or_not_it_is_active(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let open_chat = |cx: &mut VisualTestContext| {
            let session = store.update(cx, |store, cx| {
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
            });
            session.update(cx, |session, cx| {
                session.update_metadata(|metadata| metadata.title = "Old name".into(), cx)
            });
            workspace.update_in(cx, |workspace, window, cx| {
                let weak = cx.entity().downgrade();
                let chat = cx.new(|cx| {
                    ChatView::new(
                        session.clone(),
                        store.clone(),
                        project.clone(),
                        weak,
                        window,
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
                chat
            })
        };
        let background = open_chat(cx);
        let active = open_chat(cx);
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        let rename = |chat: &Entity<ChatView>,
                      text: &str,
                      finish: &dyn gpui::Action,
                      cx: &mut VisualTestContext| {
            draw(cx);
            cx.update(|window, cx| {
                let target = chat.read(cx).composer.focus_handle(cx);
                target.dispatch_action(&RenameChat, window, cx);
            });
            draw(cx);
            let editor = chat
                .read_with(cx, |chat, _| chat.rename_editor.clone())
                .expect("the tab should be renaming");
            cx.update(|window, cx| {
                editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
                editor.focus_handle(cx).dispatch_action(finish, window, cx);
            });
            draw(cx);
            assert!(chat.read_with(cx, |chat, _| chat.rename_editor.is_none()));
        };
        let title = |chat: &Entity<ChatView>, cx: &mut VisualTestContext| {
            chat.read_with(cx, |chat, cx| chat.title(cx))
        };

        rename(&active, "Release notes", &menu::Confirm, cx);
        assert_eq!(title(&active, cx), "Release notes");

        rename(&background, "Ignored", &menu::Cancel, cx);
        assert_eq!(title(&background, cx), "Old name");
        rename(&background, "Background chat", &menu::Confirm, cx);
        assert_eq!(title(&background, cx), "Background chat");
    }

    #[gpui::test]
    async fn focus_left_on_a_message_scrolled_out_of_view_moves_to_the_composer(
        cx: &mut TestAppContext,
    ) {
        use agent_harness::AgentEvent;
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        for turn in 0..60 {
            crate::session::tests::feed_user(&session, &format!("question {turn}"), cx);
            crate::session::tests::feed_events(
                &session,
                vec![AgentEvent::TextDelta {
                    text: format!("Answer {turn}.\n\nSecond paragraph.\n\nThird paragraph."),
                }],
                cx,
            );
        }
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        chat.update(cx, |chat, cx| {
            chat.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        draw(cx);
        let first_reply = chat.read_with(cx, |chat, cx| {
            chat.entries(cx).iter().find_map(|entry| match entry {
                Entry::Assistant { markdown, .. } => Some(markdown.focus_handle(cx)),
                _ => None,
            })
        });
        let first_reply = first_reply.expect("an assistant reply");
        let other_session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let other_chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let other = cx.new(|cx| {
                ChatView::new(other_session, store.clone(), project.clone(), weak, window, cx)
            });
            workspace.split_item(
                workspace::SplitDirection::Right,
                Box::new(other.clone()),
                window,
                cx,
            );
            other
        });
        draw(cx);
        cx.update(|window, cx| window.focus(&other_chat.read(cx).composer.focus_handle(cx), cx));
        draw(cx);
        cx.update(|window, cx| window.focus(&first_reply, cx));
        draw(cx);
        assert!(cx.update(|window, cx| pane.read(cx).has_focus(window, cx)));

        chat.update(cx, |chat, cx| {
            chat.list.set_follow_mode(FollowMode::Tail);
            cx.notify();
        });
        let mut frames = String::new();
        for _ in 0..8 {
            draw(cx);
            frames.push(if cx.update(|window, cx| pane.read(cx).has_focus(window, cx)) {
                '+'
            } else {
                '-'
            });
        }
        assert_eq!(frames, "++++++++", "pane focus per frame");
        let composer_focused = cx.update(|window, cx| {
            chat.read(cx).composer.focus_handle(cx).is_focused(window)
        });
        assert!(composer_focused, "focus falls back to the composer");
    }

    #[gpui::test]
    async fn model_picker_closes_on_a_click_elsewhere(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(session.clone(), store.clone(), project, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| view.model_picker.show(window, cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.model_picker.is_deployed()));
        cx.simulate_click(point(px(4.), px(4.)), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.model_picker.is_deployed()));
    }

    #[gpui::test]
    async fn at_mentions_search_project_files(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        bind_composer_keys(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/proj",
            serde_json::json!({ "src": { "main.rs": "", "lib.rs": "" }, "README.md": "" }),
        )
        .await;
        let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, "/proj".into(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(session.clone(), store.clone(), project, WeakEntity::new_invalid(), window, cx)
        });
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.composer.focus_handle(cx), cx)
        });
        cx.simulate_input("look at @");
        cx.run_until_parked();
        assert_eq!(matches(&view, cx), ["src", "README.md"]);
        cx.simulate_input("mai");
        cx.run_until_parked();
        assert_eq!(matches(&view, cx), ["main.rs"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(composer_text(&view, cx), "look at @src/main.rs ");
        let shown = view.update(cx, |view, cx| {
            view.composer.update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(shown, "look at ⋯ ");
        view.update_in(cx, |view, window, cx| {
            view.composer.update(cx, |editor, cx| {
                editor.backspace(&editor::actions::Backspace, window, cx);
                editor.backspace(&editor::actions::Backspace, window, cx);
            })
        });
        assert_eq!(composer_text(&view, cx), "look at ");
    }

    #[gpui::test]
    async fn a_selection_becomes_one_removable_chip(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        let path = directory.path().join("src/panel.rs");
        let add = |cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                let reference = SelectionRef::new(
                    Some(path.clone()),
                    11,
                    28,
                    Some("rust".to_string()),
                    "pub fn visible_chat() {}\nfn second() {}\n",
                );
                view.insert_composer_reference(ComposerRefTarget::Selection(reference), window, cx);
            })
        };
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("please explain", window, cx))
        });

        add(cx);
        add(cx);
        assert_eq!(
            composer_text(&view, cx),
            "please explain @src/panel.rs L11-L28",
            "the same region is only added once"
        );
        view.read_with(cx, |view, _| assert_eq!(view.composer_refs.len(), 1));
        let shown = view.update(cx, |view, cx| {
            view.composer
                .update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(
            shown, "please explain ⋯",
            "the composer shows a chip instead of the code or the token"
        );

        let removed = view.update(cx, |view, cx| view.delete_composer_ref_at_caret(false, cx));
        assert!(removed, "backspace next to a chip removes the whole chip");
        assert_eq!(composer_text(&view, cx), "please explain");
        view.read_with(cx, |view, _| assert!(view.composer_refs.is_empty()));

        add(cx);
        let id = view.read_with(cx, |view, _| view.composer_refs[0].id);
        view.update(cx, |view, cx| view.remove_composer_ref(id, cx));
        assert_eq!(
            composer_text(&view, cx),
            "please explain",
            "the close button leaves the rest of the message alone"
        );
        let shown = view.update(cx, |view, cx| {
            view.composer
                .update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(shown, "please explain", "the chip is gone as well");

        add(cx);
        let text = composer_text(&view, cx);
        let prompt = view.update(cx, |view, cx| view.expand_composer_refs(&text, cx));
        assert_eq!(
            prompt,
            "please explain 选中代码：`src/panel.rs` L11-L28（共 18 行，首行 `pub fn visible_chat() {}`）。请读取该文件中的这段代码。"
        );
        assert!(
            !prompt.contains("fn second()"),
            "the code itself never reaches the agent"
        );
        view.read_with(cx, |view, _| assert!(view.composer_refs.is_empty()));
    }

    #[gpui::test]
    async fn a_diagnostic_becomes_one_removable_chip(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        let path = directory.path().join("src/worker.rs");
        let citation = |line: u32, code: &str| DiagnosticCitation {
            path: path.clone(),
            line,
            column: 5,
            severity: "error".to_string(),
            code: Some(code.to_string()),
            message: "mismatched types".to_string(),
        };
        let add = |cx: &mut VisualTestContext, citation: DiagnosticCitation| {
            view.update_in(cx, |view, window, cx| {
                view.insert_composer_reference(
                    ComposerRefTarget::Diagnostic(citation),
                    window,
                    cx,
                );
            })
        };
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("please fix", window, cx))
        });

        add(cx, citation(42, "E0308"));
        assert_eq!(
            composer_text(&view, cx),
            "please fix @diag src/worker.rs:42:5 E0308"
        );
        let shown = view.update(cx, |view, cx| {
            view.composer
                .update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(
            shown, "please fix ⋯",
            "the composer shows a chip, not the token or the message"
        );

        add(cx, citation(42, "E0308"));
        assert_eq!(
            composer_text(&view, cx),
            "please fix @diag src/worker.rs:42:5 E0308",
            "the same file, line and code is only added once"
        );
        view.read_with(cx, |view, _| assert_eq!(view.composer_refs.len(), 1));

        add(cx, citation(42, "E0309"));
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.composer_refs.len(),
                2,
                "another rule on the same line is its own diagnostic"
            )
        });

        let removed = view.update(cx, |view, cx| view.delete_composer_ref_at_caret(false, cx));
        assert!(removed, "backspace next to a chip removes the whole chip");
        assert_eq!(composer_text(&view, cx), "please fix @diag src/worker.rs:42:5 E0308");

        let text = composer_text(&view, cx);
        let prompt = view.update(cx, |view, cx| view.expand_composer_refs(&text, cx));
        assert_eq!(
            prompt,
            "please fix src/worker.rs:42:5 error E0308 mismatched types。请读取该文件这一行附近的代码。"
        );
        view.read_with(cx, |view, _| assert!(view.composer_refs.is_empty()));

        // Sending clears the composer, so start the close-button check from an
        // empty input instead of the token the sent message consumed.
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("please fix", window, cx))
        });
        add(cx, citation(42, "E0308"));
        let id = view.read_with(cx, |view, _| view.composer_refs[0].id);
        view.update(cx, |view, cx| view.remove_composer_ref(id, cx));
        assert_eq!(
            composer_text(&view, cx),
            "please fix",
            "the close button leaves the rest of the message alone"
        );
    }

    #[gpui::test]
    async fn a_diagnostic_group_is_one_chip_that_skips_diagnostics_already_cited(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        let path = directory.path().join("src/worker.rs");
        let citation = |line: u32, message: &str| DiagnosticCitation {
            path: path.clone(),
            line,
            column: 1,
            severity: "warning".to_string(),
            code: Some("W1".to_string()),
            message: message.to_string(),
        };
        view.update_in(cx, |view, window, cx| {
            view.insert_composer_reference(
                ComposerRefTarget::Diagnostic(citation(1, "first")),
                window,
                cx,
            );
            view.insert_composer_reference(
                ComposerRefTarget::Diagnostics(vec![
                    citation(1, "first"),
                    citation(7, "second"),
                    citation(9, "third"),
                ]),
                window,
                cx,
            );
        });
        assert_eq!(
            composer_text(&view, cx),
            "@diag src/worker.rs:1:1 W1 @diagnostics 2 #1",
            "the group leaves out the diagnostic an existing chip already points at"
        );

        view.update_in(cx, |view, window, cx| {
            view.insert_composer_reference(
                ComposerRefTarget::Diagnostics(vec![citation(7, "second")]),
                window,
                cx,
            );
        });
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.composer_refs.len(),
                2,
                "a group whose diagnostics are all cited already is skipped"
            )
        });

        let text = composer_text(&view, cx);
        let prompt = view.update(cx, |view, cx| view.expand_composer_refs(&text, cx));
        assert!(
            prompt.contains("诊断（共 2 条）：\n- src/worker.rs:7:1 warning W1 second"),
            "{prompt}"
        );
        assert!(prompt.contains("- src/worker.rs:9:1 warning W1 third"), "{prompt}");
        assert!(prompt.contains("src/worker.rs:1:1 warning W1 first"), "{prompt}");
        assert!(
            !prompt.contains("@diagnostics"),
            "the chips are gone once the message is sent: {prompt}"
        );
    }

    #[gpui::test]
    async fn adding_diagnostics_without_a_chat_explains_instead_of_opening_one(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            crate::editor_bridge::add_diagnostics_to_chat(
                workspace,
                vec![DiagnosticCitation {
                    path: std::path::PathBuf::from("/work/repo/src/worker.rs"),
                    line: 42,
                    column: 5,
                    severity: "error".to_string(),
                    code: Some("E0308".to_string()),
                    message: "mismatched types".to_string(),
                }],
                false,
                window,
                cx,
            );
        });
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(
                workspace.items_of_type::<ChatView>(cx).count(),
                0,
                "no chat is opened behind the user's back"
            );
            assert_eq!(
                workspace.notification_ids().len(),
                1,
                "the user is told to open a chat first"
            );
        });
    }

    #[gpui::test]
    async fn a_batch_of_diagnostics_is_added_and_confirmed_with_a_toast(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        let path = directory.path().join("src/worker.rs");
        let citation = |line: u32, message: &str| DiagnosticCitation {
            path: path.clone(),
            line,
            column: 1,
            severity: "warning".to_string(),
            code: Some("W1".to_string()),
            message: message.to_string(),
        };

        workspace.update_in(cx, |workspace, window, cx| {
            crate::editor_bridge::add_diagnostics_to_chat(
                workspace,
                vec![citation(1, "first"), citation(7, "second")],
                true,
                window,
                cx,
            );
        });

        chat.read_with(cx, |chat, _| assert_eq!(chat.composer_refs.len(), 1));
        let text = composer_text(&chat, cx);
        assert!(
            text.starts_with("@diagnostics 2 "),
            "the batch is one reference chip for two diagnostics: {text}"
        );
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids().len(),
                1,
                "the user is told the batch reached the chat"
            );
        });
    }

    #[gpui::test]
    async fn a_second_click_on_the_same_diagnostic_reuses_its_chip(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        let path = directory.path().join("src/worker.rs");
        let citation = |line: u32, message: &str| DiagnosticCitation {
            path: path.clone(),
            line,
            column: 1,
            severity: "warning".to_string(),
            code: Some("W1".to_string()),
            message: message.to_string(),
        };
        let add = |cx: &mut VisualTestContext, citations: Vec<DiagnosticCitation>| {
            workspace.update_in(cx, |workspace, window, cx| {
                crate::editor_bridge::add_diagnostics_to_chat(
                    workspace, citations, false, window, cx,
                )
            });
        };

        add(cx, vec![citation(1, "first")]);
        chat.read_with(cx, |chat, _| assert_eq!(chat.composer_refs.len(), 1));
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids().len(),
                0,
                "adding a diagnostic the first time needs no notice"
            )
        });

        add(cx, vec![citation(1, "first")]);
        chat.read_with(cx, |chat, _| {
            assert_eq!(
                chat.composer_refs.len(),
                1,
                "clicking the same row again reuses its chip instead of adding a second one"
            )
        });
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids().len(),
                1,
                "the repeat click says the diagnostic is already in the chat"
            )
        });

        add(cx, vec![citation(1, "first"), citation(7, "second")]);
        chat.read_with(cx, |chat, _| {
            assert_eq!(
                chat.composer_refs.len(),
                2,
                "a batch after a single only adds the diagnostics no chip points at yet"
            )
        });
        assert_eq!(
            composer_text(&chat, cx),
            "@diag src/worker.rs:1:1 W1 @diagnostics 1 #1",
            "the single chip stays as it was and the batch brings only the new one"
        );
    }

    #[gpui::test]
    async fn saved_messages_are_found_even_after_the_chat_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        crate::session::tests::feed_stopped_turn(
            &session,
            "first question",
            1,
            ToolCall::Glob {
                pattern: "*.rs".into(),
            },
            cx,
        );
        crate::session::tests::feed_events(
            &session,
            vec![agent_harness::AgentEvent::TextDelta {
                text: "First answer".into(),
            }],
            cx,
        );
        crate::session::tests::feed_stopped_turn(
            &session,
            "second question",
            1,
            ToolCall::Glob {
                pattern: "*.md".into(),
            },
            cx,
        );
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        let reveal = |entry: usize, text: &str, cx: &mut VisualTestContext| {
            view.update(cx, |view, cx| {
                view.reveal_message(entry, text, cx)
                    .then_some(view.revealed_turn)
                    .flatten()
            })
        };
        let answer = session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .position(|entry| matches!(entry, Entry::Assistant { .. }))
        });
        assert_eq!(
            reveal(answer.expect("an answer"), "First answer", cx),
            Some(0)
        );
        assert_eq!(
            reveal(0, "second question", cx),
            Some(1),
            "a stale position falls back to the text"
        );
        assert_eq!(reveal(0, "never sent", cx), None);
    }

    #[gpui::test]
    async fn editing_a_stopped_message_puts_it_back_in_the_input(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        crate::session::tests::feed_stopped_turn(
            &session,
            "fix teh bug",
            1,
            ToolCall::Glob {
                pattern: "*.rs".into(),
            },
            cx,
        );
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("and the docs", window, cx));
            view.edit_last_message(window, cx);
        });
        assert_eq!(composer_text(&view, cx), "fix teh bug\n\nand the docs");
        assert!(session.read_with(cx, |session, _| session.entries().is_empty()));
        assert_eq!(
            session.read_with(cx, |session, _| session.editable_message()),
            None
        );
    }

    #[gpui::test]
    async fn at_mentions_start_with_recent_files_and_rank_files_first(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        bind_composer_keys(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/proj",
            serde_json::json!({
                "src": { "main.rs": "", "lib.rs": "" },
                "lib": {},
                "README.md": "",
            }),
        )
        .await;
        let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, "/proj".into(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        for path in ["/proj/src/lib.rs", "/proj/src/main.rs"] {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(path.into(), Default::default(), window, cx)
                })
                .await
                .expect("open file");
        }
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(session.clone(), store.clone(), project.clone(), weak, window, cx)
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.composer.focus_handle(cx), cx)
        });
        cx.simulate_input("@");
        cx.run_until_parked();
        assert_eq!(matches(&view, cx), ["main.rs", "lib.rs"]);
        cx.simulate_input("lib");
        cx.run_until_parked();
        assert_eq!(matches(&view, cx), ["lib.rs", "lib"]);
    }

    #[gpui::test]
    async fn file_links_open_read_only_in_the_side_pane(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/proj",
            serde_json::json!({ "src": { "main.rs": "fn main() {}\n" } }),
        )
        .await;
        let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, "/proj".into(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        let target = links::FileTarget {
            path: "/proj/src/main.rs".into(),
            line: Some(1),
        };
        view.update_in(cx, |view, window, cx| {
            view.open_file_in_side_pane(target, window, cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            let Some(side_pane::SidePaneContent::File { editor, .. }) = view.side_pane_content()
            else {
                panic!("expected the file in the side pane");
            };
            let editor = editor.read(cx);
            assert!(editor.read_only(cx));
            assert_eq!(editor.text(cx), "fn main() {}\n");
        });
        view.update_in(cx, |view, window, cx| view.close_side_pane(window, cx));
        assert!(view.read_with(cx, |view, _| view.side_pane_content().is_none()));
    }

    fn digest_reference() -> DigestRef {
        DigestRef {
            files: 2,
            digest: "仓库地图摘要（按被引用程度排序，共 2 个文件）：\n- src/main.rs".to_string(),
        }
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
    async fn a_digest_chip_is_inserted_once_and_removal_keeps_it_out(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });

        assert!(
            view.update_in(cx, |view, window, cx| {
                view.insert_digest_chip(digest_reference(), window, cx)
            })
        );
        assert_eq!(composer_text(&view, cx), "@digest 2");
        let shown = view.update(cx, |view, cx| {
            view.composer
                .update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(shown, "⋯", "the composer shows a chip, not the token");
        assert_eq!(
            view.read_with(cx, |view, _| view.composer_refs.len()),
            1,
            "one digest chip"
        );

        assert!(
            !view.update_in(cx, |view, window, cx| {
                view.insert_digest_chip(digest_reference(), window, cx)
            }),
            "the digest is offered once per chat"
        );

        let id = view.read_with(cx, |view, _| view.composer_refs[0].id);
        view.update(cx, |view, cx| view.remove_composer_ref(id, cx));
        assert_eq!(composer_text(&view, cx), "", "the token goes with the chip");
        assert!(
            !view.update_in(cx, |view, window, cx| {
                view.insert_digest_chip(digest_reference(), window, cx)
            }),
            "a removed digest is never put back"
        );
        assert!(view.read_with(cx, |view, _| view.composer_refs.is_empty()));
    }

    #[gpui::test]
    async fn a_chat_offers_its_digest_only_when_the_setting_is_on(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });

        update_chat_settings(cx, |content| {
            content.inject_repo_map_digest = Some(false);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        assert!(
            !view.update_in(cx, |view, window, cx| view.offer_repo_digest(window, cx)),
            "the setting turns the offer off"
        );
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.composer_refs.is_empty()));
        assert_eq!(composer_text(&view, cx), "");
    }

    #[gpui::test]
    async fn an_empty_project_offers_no_digest(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.composer_refs.is_empty()));
        assert_eq!(composer_text(&view, cx), "", "nothing is inserted");
    }

    #[gpui::test]
    async fn a_sent_digest_stays_visible_in_the_transcript(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });

        let digest = digest_reference();
        view.update_in(cx, |view, window, cx| {
            view.insert_digest_chip(digest.clone(), window, cx);
        });
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("@digest 2 请先熟悉项目", window, cx))
        });
        let prompt = view.update(cx, |view, cx| {
            let text = view.composer.read(cx).text(cx);
            view.expand_composer_refs(&text, cx)
        });
        assert!(
            prompt.contains(&digest.digest),
            "the whole digest is sent: {prompt}"
        );
        assert!(prompt.starts_with("项目摘要 · 2 文件"));

        session.update(cx, |session, cx| session.send_message(Prompt::text(prompt.clone()), cx));
        session.read_with(cx, |session, _| {
            let Some(Entry::User { text, .. }) = session.entries().last() else {
                panic!("the user message is in the transcript");
            };
            assert_eq!(
                text.as_ref(),
                prompt,
                "the transcript keeps the text the agent received"
            );
            assert!(text.contains("项目摘要 · 2 文件"));
            assert!(
                text.contains(&digest.digest),
                "the digest stays readable after sending"
            );
        });

        assert!(
            !view.update_in(cx, |view, window, cx| view.offer_repo_digest(window, cx)),
            "later turns do not offer the digest again"
        );
    }

    #[gpui::test]
    async fn dollar_menu_lists_claude_skills(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        bind_composer_keys(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let skill = directory.path().join(".claude/skills/review");
        std::fs::create_dir_all(&skill).expect("skill directory");
        std::fs::write(skill.join("SKILL.md"), "body").expect("skill file");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.composer.focus_handle(cx), cx)
        });

        cx.simulate_input("use $");
        run_until(cx, |cx| {
            store.read_with(cx, |store, _| {
                store
                    .commands(AgentKind::Claude, directory.path())
                    .is_some_and(|catalog| catalog.loaded)
            })
        });
        assert_eq!(matches(&view, cx), ["review"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(composer_text(&view, cx), "use $review ");
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.composer_skills,
                [agent_harness::SkillRef {
                    name: "review".into(),
                    path: "claude-skill:review".into(),
                }]
            )
        });
    }

    #[gpui::test]
    async fn slash_menu_inserts_agent_commands_and_runs_wu_commands(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        bind_composer_keys(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.composer.focus_handle(cx), cx)
        });

        cx.simulate_input("/re");
        run_until(cx, |cx| {
            store.read_with(cx, |store, _| {
                store
                    .commands(AgentKind::Claude, directory.path())
                    .is_some_and(|catalog| catalog.loaded)
            })
        });
        // The wu app commands sit after the agent's, so `repo-map` joins this list.
        assert_eq!(matches(&view, cx), ["review", "resume", "repo-map"]);
        cx.simulate_keystrokes("down down down enter");
        assert_eq!(composer_text(&view, cx), "/review <[pr number]> ");
        let shown = view.update(cx, |view, cx| {
            view.composer.update(cx, |editor, cx| editor.display_text(cx))
        });
        assert_eq!(shown, "⋯ ");
        view.read_with(cx, |view, _| assert!(view.command_menu.is_none()));

        view.update_in(cx, |view, window, cx| {
            view.composer.update(cx, |editor, cx| editor.clear(window, cx))
        });
        cx.simulate_input("/");
        assert!(matches(&view, cx).contains(&"compact".to_string()));
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, _| assert!(view.command_menu.is_none()));
        cx.simulate_input("sto");
        assert_eq!(matches(&view, cx), ["stop"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(composer_text(&view, cx), "");

        cx.simulate_input("/");
        let names = matches(&view, cx);
        assert!(!names.contains(&"usage".to_string()));
        assert_eq!(names.iter().filter(|name| *name == "model").count(), 1);
        cx.simulate_keystrokes("escape");
        cx.simulate_input("usage now");
        cx.simulate_keystrokes("enter");
        assert_eq!(composer_text(&view, cx), "");
        session.read_with(cx, |session, _| assert!(session.entries().is_empty()));

        cx.simulate_input("/nothing-like-this");
        assert!(matches(&view, cx).is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(composer_text(&view, cx), "");
        session.read_with(cx, |session, _| {
            assert!(matches!(
                session.entries().first(),
                Some(Entry::User { text, .. }) if text.as_ref() == "/nothing-like-this"
            ))
        });
    }

    #[gpui::test]
    async fn slash_menu_shows_advertised_agent_commands(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        bind_composer_keys(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Pi, directory.path().to_path_buf(), cx)
        });
        feed_events(
            &session,
            vec![AgentEvent::AvailableCommands {
                commands: vec![SlashCommand {
                    name: "compact".into(),
                    description: "Compact the conversation".into(),
                    input_hint: Some("optional custom instructions".into()),
                    is_skill: false,
                }],
            }],
            cx,
        );
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });
        view.update_in(cx, |view, window, cx| {
            window.focus(&view.composer.focus_handle(cx), cx)
        });

        cx.simulate_input("/");
        let names = matches(&view, cx);
        assert!(names.contains(&"compact".to_string()));
        assert!(names.contains(&"model".to_string()));
        cx.simulate_input("comp");
        assert_eq!(matches(&view, cx), ["compact"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(
            composer_text(&view, cx),
            "/compact <optional custom instructions> "
        );
    }
}
