mod attachments;
mod background_tasks;
mod completion;
mod compare;
mod composer;
mod dictation;
mod diff_view;
mod image_viewer;
mod links;
mod messages;
mod mermaid;
mod outline;
mod persistence;
mod queue_panel;
mod search;
mod setup;
mod composer_refs;
mod side_pane;
mod todo_panel;

#[cfg(test)]
mod tests;

pub(crate) use composer_refs::{ComposerRefTarget, DiagnosticCitation, SelectionRef};

use crate::{
    AgentChatSettings, AgentKind, MoveChatToPanel, MoveChatToTab, RenameChat, Send, Stop,
    SubmitAnswer,
    chat_style::{
        Chip, accent, flavour_seed, hairline, ink, page, text_faint, ui, wash,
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
use i18n::t;
use settings::{AgentChatSendKey, Settings as _, SettingsStore};
use gpui::Font;
use theme_settings::ThemeSettings;
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, Bounds, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, IntoElement, ParentElement, KeyContext, Pixels,
    Render, ScrollHandle, SharedString, StyleRefinement, Styled, ObjectFit, Subscription, Svg,
    ease_out_quint, Task, TextStyleRefinement, UnderlineStyle, WeakEntity, Window, canvas, div, img,
    point, px, size, svg,
};
use markdown::{
    CodeBlockRenderer, HeadingLevelStyles, Markdown, MarkdownElement, MarkdownFont,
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
    CommonAnimationExt as _, ContextMenu, Icon, IconName, IconSize, Label,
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
    /// The worktree's restore flag, looked up once for every frame.
    restore_state: crate::checkpoint::RestoreState,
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
                    && crate::has_deepseek_api_key(cx)
                {
                    this.first_run_setup_prompt = None;
                    cx.notify();
                }
            }),
        ];
        let restore_state = crate::checkpoint::restore_state(&session.read(cx).metadata().cwd);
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
            restore_state,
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
