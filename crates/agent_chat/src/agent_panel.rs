use crate::{
    AgentChatSettings, AgentKind, ContinueSavedChat, NewClaudeChat, NewCodexChat, NewDeepSeekChat,
    NewOpencodeChat, NewPiChat, ToggleFocus,
    chat_style::{accent, ink, selected_row, text_faint, ui, wash},
    chat_view::ChatView,
    session::{
        AgentSession, AgentStore, ChatListPrefs, ChatOutcome, RunSettings, SessionSummary,
        TitleSource,
    },
};
use agent_harness::PermissionMode;
use anyhow::Result;
use editor::{Editor, EditorEvent};
use gpui::{
    Action, Animation, AnimationExt as _, AnyElement, App, AsyncWindowContext, Bounds, ClickEvent,
    ClipboardItem, Context, CursorStyle, DismissEvent, EdgeFade, Element, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, GlobalElementId, Hsla, InspectorElementId,
    IntoElement, LayoutId, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, PromptButton, PromptLevel, Render, RenderOnce, ScrollHandle,
    SharedString, Styled, Subscription, Svg, TextStyleRefinement, Transformation, WeakEntity, Window,
    anchored, deferred, div, list, percentage, point, px, rgb, svg,
};
use i18n::{n, t, tc};
use project::Project;
use settings::{DockSide, Settings as _};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    time::Duration,
};
use time::OffsetDateTime;
use ui::{
    Clickable, ContextMenu, ContextMenuEntry, IconName, IconPosition, PopoverMenu, Toggleable,
    Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    SaveIntent, SplitDirection, Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};
use wu_actions::NewPiChatInWorktree;

mod saved_messages;

const AGENT_PANEL_KEY: &str = "AgentPanel";

const SPACE_SM: f32 = 8.0;
const LIST_GAP: f32 = 2.0;
const LIST_PAD_TOP: f32 = 4.0;
const SECTION_GAP: f32 = 12.0;
const DISCLOSURE_HEADER_HEIGHT: f32 = 28.0;
const DISCLOSURE_BODY_INSET: f32 = 4.0;
pub(crate) const HEADER_CONTROL_SIZE: f32 = 29.0;
const HARNESS_ICON_SIZE: f32 = 13.0;
const COMPACT_TIME_WIDTH: f32 = 30.0;
const LABEL_FADE_BAND: f32 = 20.0;
const LIST_FADE_BAND: f32 = 24.0;
const LIST_OVERDRAW: f32 = 1200.;
const CLAUDE_BRAND: u32 = 0xD97757;
const SPINNER_PERIOD: Duration = Duration::from_millis(750);
const SPINNER_DIM: f32 = 0.1;
const SPINNER_CELL: f32 = 2.0;
const SPINNER_RING: [[f32; 2]; 3] = [[0.0, 1.0], [5.0, 2.0], [4.0, 3.0]];

pub fn init(cx: &mut App) {
    workspace::register_serializable_item::<ChatView>(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                if agent_chat_enabled(cx) {
                    workspace.toggle_panel_focus::<AgentPanel>(window, cx);
                }
            })
            .register_action(|workspace, _: &NewClaudeChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Claude, window, cx);
                }
            })
            .register_action(|workspace, _: &NewCodexChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Codex, window, cx);
                }
            })
            .register_action(|workspace, _: &NewOpencodeChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Opencode, window, cx);
                }
            })
            .register_action(|workspace, _: &NewDeepSeekChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::DeepSeek, window, cx);
                }
            })
            .register_action(|workspace, _: &NewPiChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Pi, window, cx);
                }
            })
            .register_action(|workspace, action: &NewPiChatInWorktree, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat_in_worktree(workspace, action.path.clone(), window, cx);
                }
            })
            .register_action(|workspace, _: &ContinueSavedChat, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::saved_chats::toggle(workspace, window, cx);
                }
            });
    })
    .detach();
}

pub(crate) fn agent_chat_enabled(cx: &App) -> bool {
    AgentChatSettings::get_global(cx).enabled
}

pub(crate) fn chat_roots(project: &Entity<Project>, cx: &App) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    if roots.is_empty() {
        vec![paths::home_dir().clone()]
    } else {
        roots
    }
}

pub(crate) fn store_for(workspace: &Workspace, cx: &mut App) -> Entity<AgentStore> {
    AgentStore::global(workspace.app_state().languages.clone(), cx)
}

fn new_chat(
    workspace: &mut Workspace,
    kind: AgentKind,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(session) = create_session(workspace, kind, cx) {
        open_chat(workspace, session, window, cx);
    }
}

fn new_chat_in_worktree(
    workspace: &mut Workspace,
    cwd: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(session) = create_session_at(workspace, AgentKind::Pi, cwd, cx) {
        open_chat(workspace, session, window, cx);
    }
}

pub(crate) fn create_session(
    workspace: &mut Workspace,
    kind: AgentKind,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    create_session_with_choice(workspace, kind, None, cx)
}

fn create_session_with_choice(
    workspace: &mut Workspace,
    kind: AgentKind,
    settings: Option<RunSettings>,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    let project = workspace.project().clone();
    let cwd = chat_roots(&project, cx)
        .into_iter()
        .next()
        .unwrap_or_else(|| paths::home_dir().clone());
    create_session_at_with_settings(workspace, kind, cwd, settings, cx)
}

fn create_session_at(
    workspace: &mut Workspace,
    kind: AgentKind,
    cwd: PathBuf,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    create_session_at_with_settings(workspace, kind, cwd, None, cx)
}

fn create_session_at_with_settings(
    workspace: &mut Workspace,
    kind: AgentKind,
    cwd: PathBuf,
    settings: Option<RunSettings>,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    let project = workspace.project().clone();
    if project.read(cx).is_via_remote_server() {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<AgentPanel>(),
                t!("Agent chats only work in local projects for now.").to_string(),
            )
            .autohide(),
            cx,
        );
        return None;
    }
    let store = store_for(workspace, cx);
    Some(store.update(cx, |store, cx| match settings {
        Some(settings) => store.create_session_with_settings(kind, cwd, settings, cx),
        None => store.create_session(kind, cwd, cx),
    }))
}

/// The chat the user is looking at: the focused tab, else the docked chat,
/// else the chat in an open chat panel, else the most recently opened chat tab.
pub(crate) fn visible_chat(workspace: &Workspace, cx: &App) -> Option<Entity<ChatView>> {
    workspace
        .active_item_as::<ChatView>(cx)
        .or_else(|| {
            workspace
                .items_of_type::<ChatView>(cx)
                .find(|view| view.read(cx).is_docked())
        })
        .or_else(|| crate::chat_panel::visible_chat(workspace, cx))
        .or_else(|| workspace.items_of_type::<ChatView>(cx).last())
}

/// Settings a chat opened on the user's behalf should start from: the harness
/// and model of the chat the user is looking at, then the most recently used
/// chat, then the configured defaults.
pub(crate) fn preferred_chat_settings(
    workspace: &Workspace,
    cx: &mut App,
) -> (AgentKind, Option<RunSettings>) {
    let (kind, settings) = if let Some(view) = visible_chat(workspace, cx) {
        let session = view.read(cx).session().read(cx);
        choose_chat_settings(
            Some((session.kind(), session.settings().clone())),
            None,
            AgentChatSettings::get_global(cx).agents(),
        )
    } else {
        let recent = store_for(workspace, cx)
            .read(cx)
            .sessions_metadata()
            .find(|metadata| !metadata.side_chat && metadata.parent_id.is_none())
            .map(|metadata| (metadata.kind, metadata.settings.clone()));
        choose_chat_settings(None, recent, AgentChatSettings::get_global(cx).agents())
    };

    // Approving tool calls is a per-chat decision, so the new chat starts at
    // the configured default instead of carrying over the other chat's mode.
    let permission = AgentChatSettings::get_global(cx).default_permission(kind);
    (
        kind,
        settings.map(|settings| inherit_model_settings(&settings, permission)),
    )
}

/// The model choices of `source`, with `permission` standing in for its
/// approval mode.
///
/// Built field by field instead of cloning `source` and overwriting the
/// permission, so a field added to [`RunSettings`] later is not inherited by
/// accident.
fn inherit_model_settings(source: &RunSettings, permission: PermissionMode) -> RunSettings {
    RunSettings {
        model: source.model.clone(),
        reasoning: source.reasoning,
        options: source.options.clone(),
        permission,
    }
}

fn choose_chat_settings(
    visible: Option<(AgentKind, RunSettings)>,
    recent: Option<(AgentKind, RunSettings)>,
    agents: &[AgentKind],
) -> (AgentKind, Option<RunSettings>) {
    if let Some((kind, settings)) = visible {
        return (kind, Some(settings));
    }
    if let Some((kind, settings)) = recent {
        return (kind, Some(settings));
    }
    (
        agents.first().copied().unwrap_or(AgentKind::Claude),
        None,
    )
}

pub(crate) fn chat_view_for(
    workspace: &Workspace,
    session: &Entity<AgentSession>,
    cx: &App,
) -> Option<Entity<ChatView>> {
    workspace
        .items_of_type::<ChatView>(cx)
        .find(|view| {
            let view = view.read(cx);
            view.session() == session && !view.is_subagent()
        })
        .or_else(|| crate::chat_panel::docked_chat_for(workspace, session, cx))
}

pub(crate) fn open_chat(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_chat_in(workspace, session, false, window, cx)
}

/// Creates a new chat with the harness and model the user was last using, and
/// immediately sends the given prompt. Does nothing when no agent is visible;
/// remote projects are rejected by [`create_session`].
pub fn open_chat_with_prompt(
    workspace: &mut Workspace,
    prompt: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (kind, settings) = preferred_chat_settings(workspace, cx);
    if let Some(session) = create_session_with_choice(workspace, kind, settings, cx) {
        open_chat(workspace, session.clone(), window, cx);
        session.update(cx, |session, cx| session.send_message(prompt, cx));
    }
}

fn open_chat_in(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    split: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) {
        return;
    }
    let kind = session.read(cx).kind();
    let store = store_for(workspace, cx);
    store.update(cx, |store, cx| store.update_agent_if_due(kind, cx));
    if !split && crate::chat_panel::should_open_in_panel(workspace, cx) {
        crate::chat_panel::show_chat_in_panel(workspace, session, store, window, cx);
        return;
    }
    if let Some(view) = chat_view_for(workspace, &session, cx) {
        if view.read(cx).is_docked() {
            crate::chat_panel::reveal_chat(workspace, &view, window, cx);
        } else {
            workspace.activate_item(&view, true, true, window, cx);
        }
        return;
    }
    let project = workspace.project().clone();
    let weak_workspace = cx.entity().downgrade();
    let view = cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
    if split {
        workspace.split_item(SplitDirection::Right, Box::new(view), window, cx);
    } else {
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }
}

enum Renaming {
    Chat(SharedString),
}

struct RenameField {
    target: Renaming,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

struct RowMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

pub struct AgentPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    store: Entity<AgentStore>,
    focus_handle: FocusHandle,
    search: Entity<Editor>,
    renaming: Option<RenameField>,
    row_menu: Option<RowMenu>,
    session_list: ListState,
    session_list_items: Vec<SessionListItem>,
    session_list_order: Vec<SharedString>,
    session_list_heights: Vec<Pixels>,
    showing_saved: bool,
    _subscriptions: Vec<Subscription>,
}

impl AgentPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            let store = store_for(workspace, cx);
            let project = workspace.project().clone();
            let workspace_entity = cx.entity();
            let weak_workspace = workspace_entity.downgrade();
            cx.new(|cx| {
                let search = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text(&t!("Search chats…"), window, cx);
                    editor.set_text_style_refinement(TextStyleRefinement {
                        font_size: Some(ui(13.).into()),
                        ..Default::default()
                    });
                    editor
                });
                Self {
                    _subscriptions: vec![
                        cx.observe(&store, |_, _, cx| cx.notify()),
                        cx.observe(&project, |_, _, cx| cx.notify()),
                        cx.subscribe(&search, |_, _, event: &EditorEvent, cx| {
                            if matches!(event, EditorEvent::BufferEdited) {
                                cx.notify();
                            }
                        }),
                        cx.subscribe(&workspace_entity, |_, _, event: &workspace::Event, cx| {
                            if matches!(event, workspace::Event::ActiveItemChanged) {
                                cx.notify();
                            }
                        }),
                    ],
                    workspace: weak_workspace,
                    project,
                    store,
                    focus_handle: cx.focus_handle(),
                    search,
                    renaming: None,
                    row_menu: None,
                    session_list: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW)),
                    session_list_items: Vec::new(),
                    session_list_order: Vec::new(),
                    session_list_heights: Vec::new(),
                    showing_saved: false,
                }
            })
        })
    }

    fn open_session(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .store
            .update(cx, |store, cx| store.open_session(&id, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let session = task.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat(workspace, session, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn fork(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .store
            .update(cx, |store, cx| store.fork_session(&id, false, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let session = task.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat_in(workspace, session, false, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    /// Renames a chat with the agent, once, when the user asks from the menu.
    fn retitle_with_model(&mut self, id: SharedString, cx: &mut Context<Self>) {
        let opening = self
            .store
            .update(cx, |store, cx| store.open_session(&id, cx));
        cx.spawn(async move |_, cx| {
            let session = opening.await?;
            session.update(cx, |session, cx| session.request_smart_title(true, cx));
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn close_views(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                let open_views: Vec<_> = workspace
                    .items_of_type::<ChatView>(cx)
                    .filter(|view| view.read(cx).session().read(cx).metadata().id == id)
                    .collect();
                for view in open_views {
                    for pane in workspace.panes().to_vec() {
                        pane.update(cx, |pane, cx| {
                            if pane.index_for_item(&view).is_some() {
                                pane.close_item_by_id(
                                    view.entity_id(),
                                    SaveIntent::Skip,
                                    window,
                                    cx,
                                )
                                .detach_and_log_err(cx);
                            }
                        });
                    }
                }
            })
            .log_err();
    }

    fn confirm_delete(
        &mut self,
        id: SharedString,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Delete \"{title}\"?", title = title),
            Some(&t!(
                "The chat and its history are removed from WuIDE. This can't be undone."
            )),
            &[
                PromptButton::new(t!("Delete")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                this.close_views(&id, window, cx);
                this.store
                    .update(cx, |store, cx| store.delete_session(&id, cx));
            })
            .log_err();
        })
        .detach();
    }

    fn start_rename(
        &mut self,
        target: Renaming,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let font_size = match target {
            Renaming::Chat(_) => ui(13.),
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(font_size.into()),
                ..Default::default()
            });
            editor.set_text(current, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    this.finish_rename(true, window, cx);
                }
            },
        );
        window.focus(&editor.focus_handle(cx), cx);
        self.renaming = Some(RenameField {
            target,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.renaming.take() else {
            return;
        };
        if save {
            let text = field.editor.read(cx).text(cx);
            self.store.update(cx, |store, cx| match &field.target {
                Renaming::Chat(id) => store.rename_session(id, text, cx),
            });
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn show_row_menu(
        &mut self,
        session: &SessionSummary,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id: SharedString = session.id.clone().into();
        let title = session.title.clone();
        let pinned = session.pinned;
        let archived = session.archived_at.is_some();
        let auto_named = session.title_source == Some(TitleSource::Auto);
        let native_id = session.native_session_id.clone();
        let panel = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let action = |panel: &WeakEntity<AgentPanel>,
                          handler: Box<
                dyn Fn(&mut AgentPanel, &mut Window, &mut Context<AgentPanel>),
            >| {
                let panel = panel.clone();
                move |window: &mut Window, cx: &mut App| {
                    panel
                        .update(cx, |panel, cx| handler(panel, window, cx))
                        .log_err();
                }
            };
            let pin_label = if pinned {
                tc!("chat", "Unpin")
            } else {
                tc!("chat", "Pin")
            };
            let menu = menu
                .entry(t!("Rename"), None, {
                    let (id, title) = (id.clone(), title.clone());
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| {
                            panel.start_rename(
                                Renaming::Chat(id.clone()),
                                title.to_string(),
                                window,
                                cx,
                            )
                        }),
                    )
                })
                .item({
                    let id = id.clone();
                    let handler = action(
                        &panel,
                        Box::new(move |panel, _, cx| panel.retitle_with_model(id.clone(), cx)),
                    );
                    ContextMenuEntry::new(t!("Rename with AI"))
                        .handler(move |window, cx| handler(window, cx))
                        .disabled(!auto_named)
                })
                .entry(pin_label, None, {
                    let id = id.clone();
                    action(
                        &panel,
                        Box::new(move |panel, _, cx| {
                            panel
                                .store
                                .update(cx, |store, cx| store.set_pinned(&id, !pinned, cx))
                        }),
                    )
                })
                .separator()
                .entry(t!("Fork Chat"), None, {
                    let id = id.clone();
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| panel.fork(id.clone(), window, cx)),
                    )
                });
            let menu = match native_id.clone() {
                Some(native_id) => menu.entry(t!("Copy Agent Session ID"), None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(native_id.clone()))
                }),
                None => menu,
            };
            menu.separator()
                .entry(
                    if archived {
                        t!("Unarchive")
                    } else {
                        t!("Archive")
                    },
                    None,
                    {
                        let id = id.clone();
                        action(
                            &panel,
                            Box::new(move |panel, _, cx| {
                                panel.store.update(cx, |store, cx| {
                                    store.set_archived(&id, !archived, false, cx)
                                })
                            }),
                        )
                    },
                )
                .entry(t!("Delete…"), None, {
                    let (id, title) = (id.clone(), title.clone());
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| {
                            panel.confirm_delete(id.clone(), title.clone(), window, cx)
                        }),
                    )
                })
        });
        let dismiss = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.row_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.row_menu = Some(RowMenu {
            menu,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn new_chat_menu(&self) -> impl IntoElement {
        let workspace = self.workspace.clone();
        PopoverMenu::new("agent-panel-new-chat")
            .trigger(HeaderButton::new(
                "agent-panel-new-chat-trigger",
                IconName::Plus,
                t!("New Chat"),
            ))
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let workspace = workspace.clone();
                let settings = AgentChatSettings::get_global(cx);
                let agents = settings.agents().to_vec();
                let deepseek_key_configured = settings.has_deepseek_api_key();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let menu = agents.into_iter().fold(menu, |menu, kind| {
                        let workspace = workspace.clone();
                        let label = if kind == AgentKind::DeepSeek && !deepseek_key_configured {
                            SharedString::from(format!(
                                "{} ({})",
                                kind.label(),
                                t!("missing API key")
                            ))
                        } else {
                            kind.label().into()
                        };
                        menu.entry(
                            label,
                            Some(new_chat_action(kind)),
                            move |window, cx| {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        new_chat(workspace, kind, window, cx)
                                    })
                                    .log_err();
                            },
                        )
                    });
                    menu.separator().entry(
                        t!("Continue Saved Chat…"),
                        Some(ContinueSavedChat.boxed_clone()),
                        move |window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    crate::saved_chats::toggle(workspace, window, cx)
                                })
                                .log_err();
                        },
                    )
                }))
            })
    }

    /// View options for the list. They live here rather than in Settings because
    /// they only change what this panel shows.
    fn list_options_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let prefs = self.store.read(cx).list_prefs().clone();
        let store = self.store.clone();
        PopoverMenu::new("agent-panel-list-options")
            .trigger(HeaderButton::new(
                "agent-panel-list-options-trigger",
                IconName::Settings,
                t!("Chat list options"),
            ))
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let store = store.clone();
                let group_by_project = prefs.group_by_project;
                let all_projects = prefs.all_projects;
                let compact_rows = prefs.compact_rows;
                let archived_open = !prefs
                    .collapsed_sections
                    .iter()
                    .any(|section| section == ARCHIVED_KEY);
                let archived_entry = {
                    let store = store.clone();
                    ContextMenuEntry::new(t!("Archived"))
                        .toggleable(IconPosition::Start, archived_open)
                        .handler(move |_, cx| {
                            store.update(cx, |store, cx| {
                                store.update_list_prefs(
                                    |prefs| {
                                        let archived = prefs
                                            .collapsed_sections
                                            .iter()
                                            .position(|section| section == ARCHIVED_KEY);
                                        match archived {
                                            Some(index) => {
                                                prefs.collapsed_sections.remove(index);
                                            }
                                            None => prefs
                                                .collapsed_sections
                                                .push(ARCHIVED_KEY.to_string()),
                                        }
                                    },
                                    cx,
                                )
                            })
                        })
                };
                let group_by_project_entry = {
                    let store = store.clone();
                    ContextMenuEntry::new(t!("Group by Project"))
                        .toggleable(IconPosition::Start, group_by_project)
                        .handler(move |_, cx| {
                            store.update(cx, |store, cx| {
                                store.update_list_prefs(
                                    |prefs| prefs.group_by_project = !group_by_project,
                                    cx,
                                )
                            })
                        })
                };
                let all_projects_entry = {
                    let store = store.clone();
                    ContextMenuEntry::new(t!("Show All Projects"))
                        .toggleable(IconPosition::Start, all_projects)
                        .handler(move |_, cx| {
                            store.update(cx, |store, cx| {
                                store.update_list_prefs(
                                    |prefs| prefs.all_projects = !all_projects,
                                    cx,
                                )
                            })
                        })
                };
                let compact_rows_entry = {
                    ContextMenuEntry::new(t!("Compact Rows"))
                        .toggleable(IconPosition::Start, compact_rows)
                        .handler(move |_, cx| {
                            store.update(cx, |store, cx| {
                                store.update_list_prefs(
                                    |prefs| prefs.compact_rows = !compact_rows,
                                    cx,
                                )
                            })
                        })
                };
                let menu = ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.item(group_by_project_entry)
                        .item(all_projects_entry)
                        .item(compact_rows_entry)
                        .item(archived_entry)
                });
                Some(menu)
            })
    }

    fn toggle_saved_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.showing_saved = !self.showing_saved;
        let placeholder = if self.showing_saved {
            t!("Search saved messages…")
        } else {
            t!("Search chats…")
        };
        self.search.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder, window, cx)
        });
        cx.notify();
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .flex_none()
            .child(
                h_flex()
                    .gap(px(4.))
                    .px(px(SPACE_SM))
                    .pt(px(8.))
                    .pb(px(4.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(HEADER_CONTROL_SIZE))
                            .gap(px(SPACE_SM))
                            .px(px(SPACE_SM))
                            .text_size(ui(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.text.opacity(0.8))
                            .child(faded_label(
                                "agent-panel-title",
                                false,
                                if self.showing_saved {
                                    t!("Saved Messages")
                                } else {
                                    t!("Chats")
                                },
                            )),
                    )
                    .child(
                        HeaderButton::new(
                            "agent-panel-saved-messages",
                            IconName::Bookmark,
                            if self.showing_saved {
                                t!("Back to Chats")
                            } else {
                                t!("Saved Messages")
                            },
                        )
                        .toggle_state(self.showing_saved)
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.toggle_saved_messages(window, cx)
                            }),
                        ),
                    )
                    .child(self.list_options_menu(cx))
                    .child(self.new_chat_menu()),
            )
            .child(
                div().px(px(SPACE_SM)).pb(px(4.)).child(
                    h_flex()
                        .gap(px(SPACE_SM))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .bg(ink(0.04, cx))
                        .text_size(ui(13.))
                        .child(glyph(IconName::AgentMagnifer, 16., colors.text_muted))
                        .child(div().flex_1().min_w_0().child(self.search.clone())),
                ),
            )
    }

    fn render_empty_state(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let text = colors.text;
        let hover = colors.element_hover;
        let agents = AgentChatSettings::get_global(cx).agents();
        let only_one = agents.len() == 1;
        let new_chat_button = |kind: AgentKind| {
            let workspace = self.workspace.clone();
            h_flex()
                .id(SharedString::from(format!(
                    "agent-panel-empty-{}",
                    kind.label()
                )))
                .w_full()
                .h(px(32.))
                .gap(px(SPACE_SM))
                .px(px(10.))
                .rounded(px(7.))
                .border_1()
                .border_color(ink(0.06, cx))
                .bg(ink(0.04, cx))
                .text_size(ui(13.))
                .text_color(text)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| {
                    workspace
                        .update(cx, |workspace, cx| new_chat(workspace, kind, window, cx))
                        .log_err();
                })
                .child(glyph(
                    agent_logo(kind),
                    16.,
                    agent_tint(kind).unwrap_or(text),
                ))
                .child(if only_one {
                    t!("New {agent} chat", agent = kind.label())
                } else {
                    kind.label().into()
                })
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px(px(SPACE_SM * 2.))
            .pb(px(40.))
            .child(glyph(IconName::AgentChatRoundLine, 28., text_faint(cx)))
            .child(
                div()
                    .pt(px(10.))
                    .text_size(ui(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text)
                    .child(t!("No chats yet")),
            )
            .child(
                div()
                    .pt(px(2.))
                    .text_size(ui(12.))
                    .text_color(text_faint(cx))
                    .child(t!("Start one with an agent.")),
            )
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(220.))
                    .pt(px(16.))
                    .gap(px(6.))
                    .children(agents.iter().map(|kind| new_chat_button(*kind))),
            )
    }

    fn active_chat_id(&self, cx: &App) -> Option<String> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let view = workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<ChatView>())
            .or_else(|| crate::chat_panel::visible_chat(workspace, cx))?;
        let id = view.read(cx).session().read(cx).metadata().id.clone();
        Some(id)
    }

    fn rename_field(&self, editor: &Entity<Editor>, cx: &Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_w_0()
            .h(px(21.))
            .my(px(-2.))
            .px(px(4.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(accent(cx))
            .bg(ink(0.03, cx))
            .text_color(cx.theme().colors().text)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.finish_rename(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.finish_rename(false, window, cx)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(editor.clone()),
            )
            .into_any_element()
    }

    fn row_action(
        &self,
        session_id: &SharedString,
        action: RowAction,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let text_muted = colors.text_muted;
        let (key, icon, text, show_label, icon_color) = match action {
            RowAction::Pin { pinned } => (
                "pin",
                IconName::AgentPin,
                if pinned {
                    tc!("chat", "Unpin")
                } else {
                    tc!("chat", "Pin")
                },
                false,
                if pinned { colors.text } else { text_muted },
            ),
        };
        let rest = wash(0.10, cx);
        let pressed = wash(0.18, cx);
        let id = session_id.clone();
        h_flex()
            .id(SharedString::from(format!(
                "agent-session-{key}-{session_id}"
            )))
            .flex_none()
            .h(px(18.))
            .gap(px(4.))
            .cursor_pointer()
            .map(|this| {
                if compact {
                    this.w(px(18.)).justify_center()
                } else {
                    this.px(px(4.))
                        .rounded(px(5.))
                        .bg(rest)
                        .hover(move |style| style.bg(pressed))
                }
            })
            .child(glyph(
                icon,
                if compact { HARNESS_ICON_SIZE } else { 11. },
                icon_color,
            ))
            .when(show_label, |this| {
                this.child(
                    div()
                        .text_size(ui(10.))
                        .text_color(text_muted)
                        .child(text.clone()),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.store.update(cx, |store, cx| match action {
                    RowAction::Pin { pinned } => store.set_pinned(&id, !pinned, cx),
                });
            }))
            .tooltip(Tooltip::text(text))
            .into_any_element()
    }

    fn render_session(
        &self,
        session: SessionSummary,
        nested: bool,
        dimmed: bool,
        now: i64,
        compact: bool,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id: SharedString = session.id.clone().into();
        let colors = cx.theme().colors();
        let text = if dimmed {
            colors.text.opacity(0.6)
        } else {
            colors.text
        };
        let subline = colors.text_muted.opacity(0.5);
        let time_color = colors.text_muted.opacity(0.8);
        let row_group = SharedString::from(format!("agent-session-row-group-{id}"));
        let status = RowStatus::of(&session);
        let status_color = status.color(cx);
        let time_ago: SharedString = format_time_ago(session.updated_at, now).into();
        let branch = session.branch.clone().map(SharedString::from);
        let row_height = row_height(compact, branch.is_some());
        let renaming = self.renaming.as_ref().filter(
            |field| matches!(&field.target, Renaming::Chat(renaming_id) if *renaming_id == id),
        );
        let title = session.title.clone();
        let menu_session = session.clone();
        let status_glyph = || -> AnyElement {
            match status {
                RowStatus::Working => {
                    mini_spinner(format!("agent-session-working-{id}").into(), cx)
                        .into_any_element()
                }
                RowStatus::Done => {
                    glyph(IconName::AgentCheck, 11., status_color).into_any_element()
                }
                _ => div()
                    .size(px(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(status_color)
                    .into_any_element(),
            }
        };
        let compact_status = compact.then(|| {
            div()
                .size(px(HARNESS_ICON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(status_glyph())
        });
        let hover_action = || {
            h_flex()
                .h(px(14.))
                .gap(px(4.))
                .items_center()
                .when(!compact, |this| this.mr(px(-4.)))
                .child(self.row_action(
                    &id,
                    RowAction::Pin {
                        pinned: session.pinned,
                    },
                    compact,
                    cx,
                ))
        };
        let corner: AnyElement = match status.label() {
            Some(label) => h_flex()
                .gap(px(4.))
                .child(status_glyph())
                .child(
                    div()
                        .text_size(ui(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(status_color)
                        .child(label),
                )
                .into_any_element(),
            None => div()
                .text_size(ui(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(time_color)
                .child(time_ago.clone())
                .into_any_element(),
        };
        let harness_icon = agent_logo(session.kind);
        let harness_tint = agent_tint(session.kind);
        let title_content = match renaming {
            Some(field) => self.rename_field(&field.editor, cx),
            None => faded_label(
                SharedString::from(format!("agent-session-title-{id}")),
                true,
                div().text_size(ui(13.)).line_height(px(17.)).child(title),
            )
            .into_any_element(),
        };
        let hover_bg = if selected {
            selected_row(cx)
        } else {
            colors.element_hover
        };
        let rest_text = if selected { text } else { text.opacity(0.8) };
        let row = div()
            .id(SharedString::from(format!("agent-session-row-{id}")))
            .group(row_group.clone())
            .h(px(row_height))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(8.))
            .px(px(SPACE_SM))
            .py(px(6.))
            .text_color(rest_text)
            .when(selected, |this| this.bg(selected_row(cx)))
            .hover(move |style| style.bg(hover_bg).text_color(text))
            .cursor_pointer()
            .on_click(cx.listener({
                let id = id.clone();
                let rename_title = session.title.to_string();
                move |this, event: &ClickEvent, window, cx| {
                    if event.click_count() >= 2 {
                        this.start_rename(
                            Renaming::Chat(id.clone()),
                            rename_title.clone(),
                            window,
                            cx,
                        );
                        return;
                    }
                    this.open_session(id.clone(), window, cx)
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_row_menu(&menu_session, event.position, window, cx)
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(if compact { 4. } else { SPACE_SM }))
                    .children(compact_status)
                    .child(glyph(
                        harness_icon,
                        HARNESS_ICON_SIZE,
                        harness_tint.map_or(colors.text_muted, |tint| tint.opacity(0.8)),
                    ))
                    .child(title_content)
                    .child(session_row_trailing_slot(
                        row_group,
                        compact,
                        subline,
                        div()
                            .text_size(ui(11.))
                            .text_color(time_color)
                            .child(time_ago)
                            .into_any_element(),
                        (!compact).then_some(corner),
                        Some(hover_action().into_any_element()),
                    )),
            )
            .when_some(branch.filter(|_| !compact), |this, branch| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(4.))
                        .child(glyph(IconName::AgentGitBranch, 11., subline))
                        .child(faded_label(
                            SharedString::from(format!("agent-session-branch-{id}")),
                            false,
                            div()
                                .text_size(ui(11.))
                                .line_height(px(14.))
                                .text_color(subline)
                                .child(branch),
                        ))
                        .child(div().flex_1().min_w_0()),
                )
            });
        if nested {
            div()
                .pl(px(HARNESS_ICON_SIZE + SPACE_SM))
                .child(row)
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    fn section_header(
        &self,
        key: SharedString,
        label: SharedString,
        icon: Option<IconName>,
        collapsed: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let faint = colors.text_muted.opacity(0.5);
        let label_element = faded_label(
            SharedString::from(format!("{key}-label")),
            false,
            div()
                .text_size(ui(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(faint)
                .child(label),
        );
        h_flex()
            .id(key.clone())
            .h(px(DISCLOSURE_HEADER_HEIGHT))
            .px(px(SPACE_SM))
            .gap(px(SPACE_SM))
            .cursor_pointer()
            .when_some(icon, |this, icon| {
                this.child(glyph(icon, 12., faint))
            })
            .child(label_element)
            .child(div().flex_1())
            .child(disclosure_chevron(!collapsed, faint))
            .on_click(cx.listener({
                let key = key.to_string();
                move |this, _, _, cx| {
                    let key = key.clone();
                    this.store.update(cx, |store, cx| {
                        store.update_list_prefs(
                            |prefs| {
                                if let Some(position) =
                                    prefs.collapsed_sections.iter().position(|id| *id == key)
                                {
                                    prefs.collapsed_sections.remove(position);
                                } else {
                                    prefs.collapsed_sections.push(key);
                                }
                            },
                            cx,
                        )
                    })
                }
            }))
            .into_any_element()
    }

    /// The smallest range of row measurements that must be replaced to turn
    /// `old` into `new`: rows in the common prefix and suffix keep the
    /// measurement they already have at that index.
    fn list_replacement_range<T: PartialEq>(
        old: &[T],
        new: &[T],
    ) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let mut start = 0;
        while start < old.len() && start < new.len() && old[start] == new[start] {
            start += 1;
        }
        let mut old_end = old.len();
        let mut new_end = new.len();
        while old_end > start && new_end > start && old[old_end - 1] == new[new_end - 1] {
            old_end -= 1;
            new_end -= 1;
        }
        (start..old_end, start..new_end)
    }

    fn matches_search(session: &SessionSummary, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let project = session
            .project_root
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        session.title.to_lowercase().contains(query)
            || project.contains(query)
            || session
                .branch
                .as_ref()
                .is_some_and(|branch| branch.to_lowercase().contains(query))
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> ChatList {
        let roots = chat_roots(&self.project, cx);
        let store = self.store.read(cx);
        let prefs = store.list_prefs().clone();
        let query = self.search.read(cx).text(cx).trim().to_lowercase();
        let searching = !query.is_empty();
        let sessions: Vec<SessionSummary> = store
            .sessions_in(&roots, cx)
            .into_iter()
            .filter(|session| Self::matches_search(session, &query))
            .collect();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let active_id = self.active_chat_id(cx);
        let items = list_items(&sessions, &prefs, searching, now, active_id.as_deref());
        let (order, heights): (Vec<SharedString>, Vec<Pixels>) = items
            .iter()
            .map(|item| match item {
                SessionListItem::Header { key, height, .. } => (key.clone(), px(*height)),
                SessionListItem::Session {
                    session, height, ..
                } => (
                    SharedString::from(format!("session-{}", session.id)),
                    px(*height),
                ),
            })
            .unzip();
        if order != self.session_list_order {
            // The list state stores row measurements, not session identities: a
            // session moving to the front leaves every measurement at its index
            // valid when the row heights are unchanged. Comparing keys here
            // would splice the whole list on every update.
            let (old_range, new_range) =
                Self::list_replacement_range(&self.session_list_heights, &heights);
            let scroll_top = self.session_list.logical_scroll_top();
            let anchor = self
                .session_list_order
                .get(scroll_top.item_ix)
                .cloned()
                .and_then(|key| order.iter().position(|candidate| candidate == &key));
            if old_range != new_range || !old_range.is_empty() {
                self.session_list.splice_with_height_hints(
                    old_range,
                    heights[new_range].iter().copied(),
                );
            }
            if let Some(anchor) = anchor {
                // splice_items is synchronous: it rewrites the sum tree and the
                // scroll offset in the same borrow_mut, so restoring here cannot
                // land in the wrong layout pass.
                self.session_list.scroll_to(ListOffset {
                    item_ix: anchor,
                    offset_in_item: scroll_top.offset_in_item,
                });
            }
            self.session_list_order = order;
            self.session_list_heights = heights;
        } else if heights != self.session_list_heights {
            // Same sessions in the same order: heights changed. remeasure_items
            // marks those rows for remeasure while preserving the scroll anchor.
            let (range, _) = Self::list_replacement_range(&self.session_list_heights, &heights);
            self.session_list.remeasure_items(range);
            self.session_list_heights = heights;
        }
        let empty = items.is_empty();
        self.session_list_items = items;
        ChatList {
            empty,
            searching,
            notice: self.render_auto_archive_notice(cx),
        }
    }

    fn render_list_item(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let Some(item) = self.session_list_items.get(index) else {
            return div().into_any_element();
        };
        match item {
            SessionListItem::Header {
                key,
                label,
                icon,
                collapsed,
                padding_top,
                body_inset,
                height,
            } => div()
                .w_full()
                .h(px(*height))
                .pt(px(*padding_top))
                .pb(px(*body_inset))
                .child(self.section_header(key.clone(), label.clone(), *icon, *collapsed, cx))
                .into_any_element(),
            SessionListItem::Session {
                session,
                nested,
                dimmed,
                now,
                compact,
                selected,
                height,
            } => div()
                .w_full()
                .h(px(*height))
                .pb(px(LIST_GAP))
                .child(self.render_session(
                    session.clone(),
                    *nested,
                    *dimmed,
                    *now,
                    *compact,
                    *selected,
                    cx,
                ))
                .into_any_element(),
        }
    }

    /// The one line that keeps the time rule honest: what it archived, and a way
    /// to put it back.
    fn render_auto_archive_notice(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let count = self.store.read(cx).last_auto_archive().len();
        if count == 0 {
            return None;
        }
        let colors = cx.theme().colors();
        Some(
            h_flex()
                .id("agent-auto-archive-notice")
                .w_full()
                .px(px(SPACE_SM))
                .pt(px(SPACE_SM))
                .gap(px(6.))
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(
                    div()
                        .min_w_0()
                        .child(t!("{count} chats were archived automatically", count = count)),
                )
                .child(div().child("·"))
                .child(
                    div()
                        .id("agent-auto-archive-undo")
                        .cursor_pointer()
                        .text_color(colors.text)
                        .hover(|style| style.text_color(colors.text_muted))
                        .child(t!("Undo"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.store
                                .update(cx, |store, cx| store.undo_auto_archive(cx));
                        })),
                )
                .into_any_element(),
        )
    }
}

struct ChatList {
    empty: bool,
    searching: bool,
    notice: Option<AnyElement>,
}

enum SessionListItem {
    Header {
        key: SharedString,
        label: SharedString,
        icon: Option<IconName>,
        collapsed: bool,
        padding_top: f32,
        body_inset: f32,
        height: f32,
    },
    Session {
        session: SessionSummary,
        nested: bool,
        dimmed: bool,
        now: i64,
        compact: bool,
        selected: bool,
        height: f32,
    },
}

fn list_items(
    sessions: &[SessionSummary],
    prefs: &ChatListPrefs,
    searching: bool,
    now: i64,
    active_id: Option<&str>,
) -> Vec<SessionListItem> {
    let layout = layout_list(sessions, prefs, searching);
    let mut items = Vec::new();
    for (index, group) in layout.active.into_iter().enumerate() {
        let collapsed = group.collapsed;
        let (key, label, icon, top_gap): (SharedString, SharedString, Option<IconName>, bool) =
            match &group.kind {
                GroupKind::Pinned => (
                    PINNED_KEY.into(),
                    disclosure_label(&t!("Pinned"), collapsed, group.total),
                    None,
                    false,
                ),
                GroupKind::Project(project) => (
                    project_key(project).into(),
                    disclosure_label(&project_name(project), collapsed, group.total),
                    None,
                    true,
                ),
                GroupKind::Chats => (
                    CHATS_KEY.into(),
                    disclosure_label(&t!("Chats"), collapsed, group.total),
                    None,
                    index > 0,
                ),
                GroupKind::Archived => (
                    ARCHIVED_KEY.into(),
                    disclosure_label(&t!("Archived"), collapsed, group.total),
                    Some(IconName::Archive),
                    true,
                ),
            };
        let mut padding_top = if matches!(items.last(), Some(SessionListItem::Header { .. })) {
            LIST_GAP
        } else {
            0.
        };
        if top_gap {
            padding_top += SECTION_GAP;
        }
        let body_inset = if group.rows.is_empty() {
            0.
        } else {
            DISCLOSURE_BODY_INSET
        };
        let height = padding_top + DISCLOSURE_HEADER_HEIGHT + body_inset;
        items.push(SessionListItem::Header {
            key,
            label,
            icon,
            collapsed,
            padding_top,
            body_inset,
            height,
        });
        for row in group.rows {
            let height = row_height(prefs.compact_rows, row.session.branch.is_some()) + LIST_GAP;
            items.push(SessionListItem::Session {
                session: row.session.clone(),
                nested: row.nested,
                dimmed: row.dimmed,
                now,
                compact: prefs.compact_rows,
                selected: active_id == Some(row.session.id.as_str()),
                height,
            });
        }
    }
    items
}

#[derive(Clone, Debug, PartialEq)]
enum GroupKind {
    Pinned,
    Project(PathBuf),
    Chats,
    Archived,
}

struct ListGroup<'a> {
    kind: GroupKind,
    total: usize,
    collapsed: bool,
    rows: Vec<ListRow<'a>>,
}

struct ListRow<'a> {
    session: &'a SessionSummary,
    nested: bool,
    /// A chat in the archived section reads as secondary.
    dimmed: bool,
}

struct ListLayout<'a> {
    active: Vec<ListGroup<'a>>,
}

fn needs_attention(session: &SessionSummary) -> bool {
    session.working || session.needs_input || session.unseen
}

fn layout_list<'a>(
    sessions: &'a [SessionSummary],
    prefs: &ChatListPrefs,
    searching: bool,
) -> ListLayout<'a> {
    let is_collapsed = |key: &str| prefs.collapsed_sections.iter().any(|id| id == key);
    let children_of = |parent: &SessionSummary| -> Vec<&'a SessionSummary> {
        sessions
            .iter()
            .filter(|session| {
                session.side_chat && session.parent_id.as_deref() == Some(parent.id.as_str())
            })
            .collect()
    };
    let is_top_level = |session: &SessionSummary| {
        !(session.side_chat
            && session
                .parent_id
                .as_ref()
                .is_some_and(|parent| sessions.iter().any(|other| other.id == *parent)))
    };
    let group = |kind: GroupKind, members: &[&'a SessionSummary], collapsed: bool| {
        let collapsed = collapsed && !searching;
        let dimmed = kind == GroupKind::Archived;
        let mut rows = Vec::new();
        for &session in members {
            let mut children = children_of(session);
            if collapsed {
                children.retain(|child| needs_attention(child));
                if !needs_attention(session) && children.is_empty() {
                    continue;
                }
            }
            rows.push(ListRow {
                session,
                nested: false,
                dimmed,
            });
            rows.extend(children.into_iter().map(|session| ListRow {
                session,
                nested: true,
                dimmed,
            }));
        }
        ListGroup {
            kind,
            total: members.len(),
            collapsed,
            rows,
        }
    };
    let live: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|session| is_top_level(session))
        .filter(|session| session.archived_at.is_none())
        .collect();
    let archived: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|session| is_top_level(session))
        .filter(|session| session.archived_at.is_some())
        .collect();
    let mut active = Vec::new();
    let pinned: Vec<&SessionSummary> = live
        .iter()
        .copied()
        .filter(|session| session.pinned)
        .collect();
    if !pinned.is_empty() {
        active.push(group(GroupKind::Pinned, &pinned, is_collapsed(PINNED_KEY)));
    }
    let rest: Vec<&SessionSummary> = live
        .iter()
        .copied()
        .filter(|session| !session.pinned)
        .collect();
    if prefs.group_by_project && !rest.is_empty() {
        let mut projects: Vec<&Path> = Vec::new();
        for session in &rest {
            if !projects.contains(&session.project_root.as_path()) {
                projects.push(&session.project_root);
            }
        }
        for project in projects {
            let members: Vec<&SessionSummary> = rest
                .iter()
                .copied()
                .filter(|session| session.project_root == project)
                .collect();
            active.push(group(
                GroupKind::Project(project.to_path_buf()),
                &members,
                is_collapsed(&project_key(project)),
            ));
        }
    } else if !rest.is_empty() {
        active.push(group(GroupKind::Chats, &rest, is_collapsed(CHATS_KEY)));
    }
    if !archived.is_empty() {
        active.push(group(
            GroupKind::Archived,
            &archived,
            is_collapsed(ARCHIVED_KEY),
        ));
    }
    ListLayout { active }
}

const PINNED_KEY: &str = "agent-pinned";
const CHATS_KEY: &str = "agent-chats";
const ARCHIVED_KEY: &str = "agent-archived";

fn project_key(project: &Path) -> String {
    format!("agent-project:{}", project.to_string_lossy())
}

fn disclosure_label(label: &str, collapsed: bool, count: usize) -> SharedString {
    if collapsed {
        t!("{label} ({count})", label = label, count = count)
    } else {
        SharedString::from(label.to_string())
    }
}

fn disclosure_chevron(open: bool, color: Hsla) -> impl IntoElement {
    div().flex_none().size(px(12.)).child(
        glyph(IconName::AgentArrowRight, 12., color).with_transformation(Transformation::rotate(
            percentage(if open { 0.25 } else { 0. }),
        )),
    )
}

fn agent_logo(kind: AgentKind) -> IconName {
    match kind {
        AgentKind::Claude => IconName::AgentClaude,
        AgentKind::Codex => IconName::AgentCodex,
        AgentKind::Opencode => IconName::AgentOpencode,
        AgentKind::DeepSeek => IconName::AgentDeepseek,
        AgentKind::Pi => IconName::AgentPi,
    }
}

fn agent_tint(kind: AgentKind) -> Option<Hsla> {
    match kind {
        AgentKind::Claude => Some(rgb(CLAUDE_BRAND).into()),
        AgentKind::Codex | AgentKind::Opencode | AgentKind::DeepSeek | AgentKind::Pi => None,
    }
}

pub(crate) fn glyph(icon: IconName, size: f32, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

fn row_height(compact: bool, shows_branch: bool) -> f32 {
    if shows_branch && !compact { 45. } else { 29. }
}

pub(crate) fn format_time_ago(then: i64, now: i64) -> String {
    let seconds = (now - then).max(0);
    if seconds < 60 {
        return t!("now").to_string();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return t!("{count}m", count = minutes).to_string();
    }
    let hours = minutes / 60;
    if hours < 24 {
        return t!("{count}h", count = hours).to_string();
    }
    let days = hours / 24;
    if days < 7 {
        return t!("{count}d", count = days).to_string();
    }
    if days < 30 {
        return t!("{count}w", count = days / 7).to_string();
    }
    if days < 365 {
        return t!("{count}mo", count = days / 30).to_string();
    }
    t!("{count}y", count = days / 365).to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStatus {
    Working,
    Input,
    Failed,
    Done,
    Idle,
}

impl RowStatus {
    fn of(session: &SessionSummary) -> Self {
        if session.needs_input {
            Self::Input
        } else if session.working {
            Self::Working
        } else {
            match (session.outcome, session.unseen) {
                (Some(ChatOutcome::Errored), _) => Self::Failed,
                (Some(ChatOutcome::Completed), true) => Self::Done,
                _ => Self::Idle,
            }
        }
    }

    fn label(self) -> Option<SharedString> {
        match self {
            Self::Working => Some(t!("Working")),
            Self::Input => Some(t!("Input")),
            Self::Failed => Some(t!("Failed")),
            Self::Done => Some(t!("Done")),
            Self::Idle => None,
        }
    }

    fn color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Working => accent(cx).opacity(0.55),
            Self::Input => accent(cx).opacity(0.6),
            Self::Failed => status.error.opacity(0.65),
            Self::Done => status.success.opacity(0.9),
            Self::Idle => ink(0.14, cx),
        }
    }
}

#[derive(Clone, Copy)]
enum RowAction {
    Pin { pinned: bool },
}

fn glyph_rows(cx: &App) -> [Hsla; 3] {
    let primary = accent(cx);
    let mut light = primary;
    let mut deep = primary;
    if cx.theme().appearance.is_light() {
        light.l = (light.l + 0.11).min(0.76);
        light.s *= 0.78;
        deep.l = (deep.l - 0.09).max(0.22);
    } else {
        light.l = (light.l + 0.14).min(0.90);
        light.s *= 0.72;
        deep.l = (deep.l - 0.08).max(0.);
    }
    [light, primary, deep]
}

fn spinner_opacity(phase: f32) -> f32 {
    let phase = phase.rem_euclid(1.0);
    if phase < 0.45 {
        1.0 + (SPINNER_DIM - 1.0) * (phase / 0.45)
    } else if phase < 0.92 {
        SPINNER_DIM
    } else {
        SPINNER_DIM + (1.0 - SPINNER_DIM) * ((phase - 0.92) / 0.08)
    }
}

fn mini_spinner(id: SharedString, cx: &App) -> impl IntoElement {
    let ring_length = (SPINNER_RING.len() * 2) as f32;
    v_flex().flex_none().gap(px(SPINNER_CELL / 2.)).children(
        SPINNER_RING
            .iter()
            .zip(glyph_rows(cx))
            .enumerate()
            .map(move |(row, (ring, tint))| {
                let id = id.clone();
                h_flex()
                    .gap(px(SPINNER_CELL / 2.))
                    .children(ring.iter().enumerate().map(move |(column, position)| {
                        let phase = position / ring_length;
                        div()
                            .size(px(SPINNER_CELL))
                            .rounded(px(SPINNER_CELL / 2.))
                            .bg(tint)
                            .with_animation(
                                ElementId::Name(format!("{id}-{row}-{column}").into()),
                                Animation::new(SPINNER_PERIOD).repeat(),
                                move |cell, delta| cell.opacity(spinner_opacity(delta + phase)),
                            )
                    }))
            }),
    )
}

thread_local! {
    static LIST_FADE: Cell<Option<EdgeFade>> = const { Cell::new(None) };
}

enum FadeTarget {
    Label,
    List,
}

struct EdgeFaded {
    child: AnyElement,
    scroll: ScrollHandle,
    list: Option<ListState>,
    target: FadeTarget,
}

/// The trailing slot of a session row: the pin button, and the information the
/// pin replaces while the row is hovered.
///
/// A compact row has no status label, so the slot used to reserve 18px plus the
/// gap that separated it from the title for a button nobody could see.
/// `visible_on_hover` cannot give that space back — it hides with `visibility`,
/// which keeps the layout box — so the pin is drawn over the relative time
/// instead of beside it, and the title gets the width.
///
/// A non-compact row keeps its status label in flow and the pin covers it, so
/// hovering reflows nothing either way.
fn session_row_trailing_slot(
    row_group: SharedString,
    compact: bool,
    text_color: Hsla,
    time: AnyElement,
    corner: Option<AnyElement>,
    pin: Option<AnyElement>,
) -> AnyElement {
    let mut corner = corner;
    let mut pin = pin;
    if compact {
        return div()
            .w(px(COMPACT_TIME_WIDTH))
            .relative()
            .flex_none()
            .text_right()
            .child(
                div()
                    .whitespace_nowrap()
                    .group_hover(row_group.clone(), |style| style.invisible())
                    .child(time),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .visible_on_hover(row_group)
                    .children(pin.take()),
            )
            .into_any_element();
    }
    div()
        .relative()
        .flex_none()
        .h(px(14.))
        .child(
            h_flex()
                .items_center()
                .text_color(text_color)
                .group_hover(row_group.clone(), |style| style.invisible())
                .children(corner.take()),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_end()
                .visible_on_hover(row_group)
                .children(pin.take()),
        )
        .into_any_element()
}

fn faded_label(id: impl Into<ElementId>, fill: bool, label: impl IntoElement) -> EdgeFaded {
    let scroll = ScrollHandle::new();
    EdgeFaded {
        child: div()
            .id(id)
            .when(fill, |this| this.flex_1())
            .min_w_0()
            .overflow_hidden()
            .track_scroll(&scroll)
            .flex()
            .child(div().flex_none().whitespace_nowrap().child(label))
            .into_any_element(),
        scroll,
        list: None,
        target: FadeTarget::Label,
    }
}

fn faded_list(list_state: &ListState, child: impl IntoElement) -> EdgeFaded {
    EdgeFaded {
        child: child.into_any_element(),
        scroll: ScrollHandle::new(),
        list: Some(list_state.clone()),
        target: FadeTarget::List,
    }
}

impl EdgeFaded {
    fn fade(&self, bounds: Bounds<Pixels>) -> Option<EdgeFade> {
        let unfaded = EdgeFade {
            bounds,
            band: px(LABEL_FADE_BAND),
            band_top: None,
            band_bottom: None,
            band_left: None,
            band_right: None,
            top: false,
            bottom: false,
            left: false,
            right: false,
        };
        match self.target {
            FadeTarget::Label => {
                if self.scroll.max_offset().x <= px(0.5) {
                    return None;
                }
                Some(match LIST_FADE.with(Cell::get) {
                    Some(list) => EdgeFade {
                        bounds: Bounds::from_corners(
                            point(bounds.left(), list.bounds.top()),
                            point(bounds.right(), list.bounds.bottom()),
                        ),
                        band: list.band,
                        band_right: Some(px(LABEL_FADE_BAND)),
                        top: list.top,
                        bottom: list.bottom,
                        right: true,
                        ..unfaded
                    },
                    None => EdgeFade {
                        right: true,
                        ..unfaded
                    },
                })
            }
            FadeTarget::List => {
                let list = self.list.as_ref()?;
                let offset = list.scroll_px_offset_for_scrollbar().y;
                let max_offset = list.max_offset_for_scrollbar().y;
                let top = offset < px(-0.5);
                let bottom = offset > -max_offset + px(0.5);
                (top || bottom).then_some(EdgeFade {
                    band: px(LIST_FADE_BAND),
                    top,
                    bottom,
                    ..unfaded
                })
            }
        }
    }
}

impl Element for EdgeFaded {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let fade = self.fade(bounds);
        match self.target {
            FadeTarget::Label => window.with_edge_fade(fade, |window| self.child.paint(window, cx)),
            FadeTarget::List => {
                let previous = LIST_FADE.with(|cell| cell.replace(fade));
                window.with_edge_fade(fade, |window| self.child.paint(window, cx));
                LIST_FADE.with(|cell| cell.set(previous));
            }
        }
    }
}

impl IntoElement for EdgeFaded {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(IntoElement)]
pub(crate) struct HeaderButton {
    id: ElementId,
    icon: IconName,
    tooltip: SharedString,
    open: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl HeaderButton {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        icon: IconName,
        tooltip: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            tooltip: tooltip.into(),
            open: false,
            on_click: None,
        }
    }
}

impl Clickable for HeaderButton {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(self, _: CursorStyle) -> Self {
        self
    }
}

impl Toggleable for HeaderButton {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }
}

impl RenderOnce for HeaderButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        div()
            .id(self.id)
            .size(px(HEADER_CONTROL_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(self.open, |this| this.bg(hover))
            .hover(move |style| style.bg(hover))
            .tooltip(Tooltip::text(self.tooltip))
            .when_some(self.on_click, |this, on_click| {
                this.on_click(move |event, window, cx| on_click(event, window, cx))
            })
            .child(glyph(self.icon, 16., colors.text_muted.opacity(0.8)))
    }
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub(crate) fn new_chat_action(kind: AgentKind) -> Box<dyn Action> {
    match kind {
        AgentKind::Claude => Box::new(NewClaudeChat),
        AgentKind::Codex => Box::new(NewCodexChat),
        AgentKind::Opencode => Box::new(NewOpencodeChat),
        AgentKind::DeepSeek => Box::new(NewDeepSeekChat),
        AgentKind::Pi => Box::new(NewPiChat),
    }
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl Focusable for AgentPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AgentPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat_list = self.render_list(cx);
        let has_any = !self
            .store
            .read(cx)
            .sessions_in(&chat_roots(&self.project, cx), cx)
            .is_empty();
        let body: AnyElement = if self.showing_saved {
            self.render_saved_messages(cx)
        } else if has_any {
            let session_list = self.session_list.clone();
            let render_item = cx.processor(|this, index, _, cx| this.render_list_item(index, cx));
            faded_list(
                &self.session_list,
                v_flex()
                    .id("agent-sessions")
                    .size_full()
                    .px(px(SPACE_SM))
                    .pt(px(LIST_PAD_TOP))
                    .when(chat_list.empty, |this| {
                        this.child(
                            div()
                                .px(px(SPACE_SM))
                                .pb(px(SPACE_SM))
                                .text_size(ui(12.))
                                .text_color(text_faint(cx))
                                .child(if chat_list.searching {
                                    t!("No matching chats")
                                } else {
                                    t!("No chats yet")
                                }),
                        )
                    })
                    .when(!chat_list.empty, |this| {
                        this.child(list(session_list, render_item).flex_1().min_h_0())
                    })
                    .children(chat_list.notice),
            )
            .into_any_element()
        } else {
            self.render_empty_state(cx).into_any_element()
        };
        v_flex()
            .id("agent-panel")
            .key_context("AgentPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when_some(self.row_menu.as_ref(), |this, row_menu| {
                this.child(
                    deferred(
                        anchored()
                            .position(row_menu.position)
                            .anchor(gpui::Anchor::TopLeft)
                            .child(row_menu.menu.clone()),
                    )
                    .with_priority(1),
                )
            })
    }
}

impl Panel for AgentPanel {
    fn persistent_name() -> &'static str {
        "Agent Panel"
    }

    fn panel_key() -> &'static str {
        AGENT_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentChatSettings::get_global(cx).dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let dock = match position {
            DockPosition::Left | DockPosition::Bottom => DockSide::Left,
            DockPosition::Right => DockSide::Right,
        };
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content.agent_chat.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        agent_chat_enabled(cx).then_some(IconName::AgentBot)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(n!("Agent Chats"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn enabled(&self, cx: &App) -> bool {
        agent_chat_enabled(cx)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !agent_chat_enabled(cx) {
            cx.emit(PanelEvent::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_harness::ReasoningLevel;

    #[test]
    fn a_chat_opened_for_a_selection_follows_the_chat_the_user_is_looking_at() {
        let visible = RunSettings {
            model: Some("opus-5".into()),
            ..Default::default()
        };
        let recent = RunSettings {
            model: Some("gpt-6-sol".into()),
            ..Default::default()
        };
        let (kind, settings) = choose_chat_settings(
            Some((AgentKind::Codex, visible)),
            Some((AgentKind::Claude, recent)),
            &[AgentKind::Pi],
        );
        assert_eq!(kind, AgentKind::Codex);
        assert_eq!(
            settings.and_then(|settings| settings.model).as_deref(),
            Some("opus-5")
        );
    }

    #[test]
    fn a_chat_opened_for_a_selection_falls_back_to_the_most_recent_chat() {
        let recent = RunSettings {
            model: Some("deepseek-v4".into()),
            ..Default::default()
        };
        let (kind, settings) =
            choose_chat_settings(None, Some((AgentKind::DeepSeek, recent)), &[AgentKind::Claude]);
        assert_eq!(kind, AgentKind::DeepSeek);
        assert_eq!(
            settings.and_then(|settings| settings.model).as_deref(),
            Some("deepseek-v4")
        );
    }

    #[test]
    fn a_chat_opened_for_a_selection_inherits_the_model_but_not_the_approval_mode() {
        let source = RunSettings {
            model: Some("opus-5".into()),
            reasoning: Some(ReasoningLevel::High),
            options: [("fast".to_string(), serde_json::json!(true))]
                .into_iter()
                .collect(),
            permission: PermissionMode::FullAccess,
        };
        let (kind, settings) = choose_chat_settings(Some((AgentKind::Claude, source)), None, &[]);
        let inherited = inherit_model_settings(&settings.unwrap(), PermissionMode::Auto);

        assert_eq!(kind, AgentKind::Claude);
        assert_eq!(inherited.model.as_deref(), Some("opus-5"));
        assert_eq!(inherited.reasoning, Some(ReasoningLevel::High));
        assert_eq!(inherited.options["fast"], serde_json::json!(true));
        assert_eq!(inherited.permission, PermissionMode::Auto);
        assert_ne!(
            inherited.permission,
            PermissionMode::FullAccess,
            "the source chat's approval mode must not follow the user into a new chat"
        );
    }

    #[test]
    fn a_chat_opened_for_a_selection_uses_the_configured_agent_as_a_last_resort() {
        let (kind, settings) =
            choose_chat_settings(None, None, &[AgentKind::Pi, AgentKind::Claude]);
        assert_eq!(kind, AgentKind::Pi);
        assert!(settings.is_none(), "no explicit model was ever picked");
    }

    #[test]
    fn time_ago_uses_compact_units() {
        assert_eq!(format_time_ago(1_000, 1_030), "now");
        assert_eq!(format_time_ago(0, 17 * 60), "17m");
        assert_eq!(format_time_ago(0, 5 * 3_600), "5h");
        assert_eq!(format_time_ago(0, 3 * 86_400), "3d");
        assert_eq!(format_time_ago(0, 14 * 86_400), "2w");
        assert_eq!(format_time_ago(0, 90 * 86_400), "3mo");
        assert_eq!(format_time_ago(0, 800 * 86_400), "2y");
        assert_eq!(format_time_ago(100, 0), "now");
    }

    #[test]
    fn time_ago_never_shows_zero_units() {
        const MINUTE: i64 = 60;
        const HOUR: i64 = 60 * MINUTE;
        const DAY: i64 = 24 * HOUR;
        let cases = [
            (59, "now"),
            (60, "1m"),
            (59 * MINUTE, "59m"),
            (60 * MINUTE, "1h"),
            (23 * HOUR, "23h"),
            (24 * HOUR, "1d"),
            (6 * DAY, "6d"),
            (7 * DAY, "1w"),
            (29 * DAY, "4w"),
            (30 * DAY, "1mo"),
            (359 * DAY, "11mo"),
            (360 * DAY, "12mo"),
            (364 * DAY, "12mo"),
            (365 * DAY, "1y"),
        ];
        for (elapsed, expected) in cases {
            assert_eq!(format_time_ago(0, elapsed), expected, "elapsed {elapsed}s");
        }
    }

    fn session(id: &str, project: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            kind: AgentKind::Claude,
            title: SharedString::from(id.to_string()),
            created_at: 0,
            updated_at: 0,
            working: false,
            needs_input: false,
            pinned: false,
            parent_id: None,
            side_chat: false,
            outcome: None,
            unseen: false,
            title_source: Some(TitleSource::Auto),
            archived_at: None,
            auto_archived: false,
            project_root: PathBuf::from(project),
            branch: None,
            native_session_id: None,
        }
    }

    fn row_ids(group: &ListGroup) -> Vec<String> {
        group
            .rows
            .iter()
            .map(|row| row.session.id.clone())
            .collect()
    }

    #[test]
    fn collapsed_group_keeps_rows_that_need_attention() {
        let working = SessionSummary {
            working: true,
            ..session("working", "/a")
        };
        let waiting = SessionSummary {
            needs_input: true,
            ..session("waiting", "/a")
        };
        let unseen = SessionSummary {
            unseen: true,
            ..session("unseen", "/a")
        };
        let sessions = vec![working, session("idle", "/a"), waiting, unseen];
        let prefs = ChatListPrefs {
            collapsed_sections: vec![CHATS_KEY.to_string()],
            ..ChatListPrefs::default()
        };

        let layout = layout_list(&sessions, &prefs, false);
        let [chats] = layout.active.as_slice() else {
            panic!("expected only the Chats group");
        };
        assert_eq!(chats.kind, GroupKind::Chats);
        assert!(chats.collapsed);
        assert_eq!(chats.total, 4);
        assert_eq!(row_ids(chats), ["working", "waiting", "unseen"]);

        let layout = layout_list(&sessions, &prefs, true);
        let [chats] = layout.active.as_slice() else {
            panic!("expected only the Chats group");
        };
        assert!(!chats.collapsed);
        assert_eq!(row_ids(chats), ["working", "idle", "waiting", "unseen"]);
    }

    #[test]
    fn search_hides_the_chats_group_without_matches() {
        let prefs = ChatListPrefs::default();
        let sessions = vec![session("loose", "/a")];

        let matching = layout_list(&sessions, &prefs, true);
        let kinds: Vec<&GroupKind> = matching.active.iter().map(|group| &group.kind).collect();
        assert_eq!(kinds, [&GroupKind::Chats]);

        let no_match = layout_list(&[], &prefs, true);
        assert!(no_match.active.is_empty());
    }

    #[test]
    fn archived_chats_leave_the_list_and_get_their_own_section() {
        let prefs = ChatListPrefs::default();
        let archived = SessionSummary {
            archived_at: Some(1),
            auto_archived: true,
            ..session("old", "/a")
        };
        let sessions = vec![session("live", "/a"), archived, session("live-2", "/a")];

        let layout = layout_list(&sessions, &prefs, false);
        let kinds: Vec<&GroupKind> = layout.active.iter().map(|group| &group.kind).collect();
        assert_eq!(kinds, [&GroupKind::Chats, &GroupKind::Archived]);
        assert_eq!(row_ids(&layout.active[0]), ["live", "live-2"]);
        assert_eq!(row_ids(&layout.active[1]), ["old"]);
        assert!(layout.active[1].rows[0].dimmed);

        // A search finds archived chats even while their section is collapsed.
        let collapsed = ChatListPrefs {
            collapsed_sections: vec![ARCHIVED_KEY.to_string()],
            ..ChatListPrefs::default()
        };
        let layout = layout_list(&sessions, &collapsed, true);
        assert_eq!(row_ids(&layout.active[1]), ["old"]);
    }

    #[test]
    fn row_height_tracks_visible_lines() {
        assert_eq!(row_height(true, true), 29.);
        assert_eq!(row_height(false, false), 29.);
        assert_eq!(row_height(false, true), 45.);
    }

    #[test]
    fn list_items_flatten_groups_into_measurable_rows() {
        let prefs = ChatListPrefs::default();
        let archived = SessionSummary {
            archived_at: Some(1),
            ..session("old", "/a")
        };
        let with_branch = SessionSummary {
            branch: Some("feature".into()),
            ..session("branch", "/a")
        };
        let sessions = vec![session("live", "/a"), with_branch, archived];
        let items = list_items(&sessions, &prefs, false, 100, Some("live"));
        let heights = items
            .iter()
            .map(|item| match item {
                SessionListItem::Header { height, .. } => *height,
                SessionListItem::Session { height, .. } => *height,
            })
            .collect::<Vec<_>>();
        assert_eq!(heights, [32., 31., 47., 44., 31.]);
        let rows = items
            .iter()
            .filter_map(|item| match item {
                SessionListItem::Session {
                    session, selected, ..
                } => Some((session.id.as_str(), *selected)),
                SessionListItem::Header { .. } => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(rows, [("live", true), ("branch", false), ("old", false)]);
    }

    #[test]
    fn reordering_sessions_keeps_the_scrolled_to_session_visible() {
        let old: Vec<SharedString> = ["header", "session-a", "session-b", "session-c"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();
        let new: Vec<SharedString> = ["header", "session-b", "session-a", "session-c"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();

        let (old_range, new_range) = AgentPanel::list_replacement_range(&old, &new);
        // A reorder of two adjacent rows must not replace the entire list: doing
        // so is what used to reset the scroll top to item 0.
        assert_eq!(old_range, 1..3);
        assert_eq!(new_range, 1..3);

        let heights = [px(32.), px(31.), px(31.), px(31.)];
        let list = ListState::new(old.len(), ListAlignment::Top, px(LIST_OVERDRAW));
        list.splice_with_height_hints(0..old.len(), heights.iter().copied());
        list.scroll_to(ListOffset {
            item_ix: 2,
            offset_in_item: px(7.),
        });
        assert_eq!(list.logical_scroll_top().item_ix, 2);

        // Replay the splice path render_list takes when row measurements differ:
        // replace only the changed range, then restore the scroll top by the key
        // that was at the top beforehand.
        let scroll_top = list.logical_scroll_top();
        let anchor_key = old.get(scroll_top.item_ix).cloned().unwrap();
        let anchor = new.iter().position(|candidate| candidate == &anchor_key);
        list.splice_with_height_hints(
            old_range,
            heights[new_range].iter().copied(),
        );
        assert_eq!(anchor, Some(1), "session-b moved from index 2 to index 1");
        if let Some(anchor) = anchor {
            list.scroll_to(ListOffset {
                item_ix: anchor,
                offset_in_item: scroll_top.offset_in_item,
            });
        }

        let restored = list.logical_scroll_top();
        assert_eq!(new[restored.item_ix], "session-b");
        assert_eq!(restored.offset_in_item, px(7.));
    }

    #[test]
    fn unchanged_identity_needs_no_splice_even_when_heights_differ() {
        let order: Vec<SharedString> = ["header", "session-a", "session-b"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();
        // render_list compares order separately from heights. Equal order takes
        // the remeasure path, so no identity replacement is produced at all.
        let (old_range, _) = AgentPanel::list_replacement_range(&order, &order);
        assert!(old_range.is_empty(), "identical orders need no replacement");

        let reordered: Vec<SharedString> = ["header", "session-b", "session-a"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();
        let (old_range, _) = AgentPanel::list_replacement_range(&order, &reordered);
        assert_eq!(old_range, 1..3);
    }

    #[test]
    fn last_session_moving_to_the_front_replaces_no_rows() {
        let old: Vec<SharedString> = ["header", "session-a", "session-b", "session-c"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();
        // Newest first by `updated_at`: the session that just got a message is
        // pulled from the last row to the front, so every key changes position.
        let new: Vec<SharedString> = ["header", "session-c", "session-a", "session-b"]
            .iter()
            .map(|key| SharedString::from(key.to_string()))
            .collect();
        let old_heights: Vec<Pixels> = [px(32.), px(31.), px(31.), px(31.)].into();
        let new_heights = old_heights.clone();

        let (old_range, new_range) =
            AgentPanel::list_replacement_range(&old_heights, &new_heights);
        assert!(old_range.is_empty(), "every row keeps the same measurement");
        assert_eq!(old_range, new_range);

        // With no splice, the keyed scroll anchor alone follows the session to
        // the row it now occupies.
        let list = ListState::new(old.len(), ListAlignment::Top, px(LIST_OVERDRAW));
        list.splice_with_height_hints(0..old.len(), old_heights.iter().copied());
        list.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(7.),
        });
        let scroll_top = list.logical_scroll_top();
        let anchor_key = old.get(scroll_top.item_ix).cloned();
        let anchor = anchor_key
            .and_then(|key| new.iter().position(|candidate| candidate == &key));
        assert_eq!(anchor, Some(1));
        if let Some(anchor) = anchor {
            list.scroll_to(ListOffset {
                item_ix: anchor,
                offset_in_item: scroll_top.offset_in_item,
            });
        }
        let restored = list.logical_scroll_top();
        assert_eq!(new[restored.item_ix], "session-c");
        assert_eq!(restored.offset_in_item, px(7.));
    }

    #[test]
    fn replacement_range_handles_insertions_deletions_and_reorders() {
        let before_insertion: Vec<Pixels> = [px(32.), px(31.), px(31.)].into();
        let after_insertion: Vec<Pixels> = [px(32.), px(44.), px(31.), px(31.)].into();
        let (old_range, new_range) =
            AgentPanel::list_replacement_range(&before_insertion, &after_insertion);
        assert_eq!((old_range, new_range), (1..1, 1..2));

        let before_deletion: Vec<Pixels> = [px(32.), px(31.), px(44.), px(31.)].into();
        let after_deletion: Vec<Pixels> = [px(32.), px(31.), px(31.)].into();
        let (old_range, new_range) =
            AgentPanel::list_replacement_range(&before_deletion, &after_deletion);
        assert_eq!((old_range, new_range), (2..3, 2..2));

        let before_reorder: Vec<Pixels> = [px(32.), px(40.), px(30.), px(50.)].into();
        let after_reorder: Vec<Pixels> = [px(32.), px(30.), px(40.), px(50.)].into();
        let (old_range, new_range) =
            AgentPanel::list_replacement_range(&before_reorder, &after_reorder);
        assert_eq!((old_range, new_range), (1..3, 1..3));
    }

    #[gpui::test]
    fn a_compact_row_hands_the_trailing_slot_back_to_the_title(cx: &mut gpui::TestAppContext) {
        use gpui::canvas;

        const ROW_WIDTH: f32 = 300.;
        const CORNER_WIDTH: f32 = 40.;
        const GAP: f32 = 4.;

        struct RowProbe {
            compact: bool,
            status_painted: std::rc::Rc<std::cell::RefCell<bool>>,
        }

        impl Render for RowProbe {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let row_group = SharedString::from("probe-row");
                let compact = self.compact;
                let status_painted = self.status_painted.clone();
                // The row sits below the pointer's initial position so the
                // hovered measurement is a real hover, not the state a fresh
                // window starts in.
                div().pt(px(50.)).child(
                    div()
                        .group(row_group.clone())
                        .w(px(ROW_WIDTH))
                        .h(px(30.))
                        .flex()
                        .gap(px(GAP))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "probe-title".into())
                                .child("Session title"),
                        )
                        .child(session_row_trailing_slot(
                            row_group,
                            compact,
                            Hsla::default(),
                            div()
                                .text_size(ui(11.))
                                .debug_selector(|| "probe-time".into())
                                .child("5m")
                                .into_any_element(),
                            (!compact).then(|| {
                                div()
                                    .w(px(CORNER_WIDTH))
                                    .h(px(14.))
                                    .debug_selector(|| "probe-corner".into())
                                    .child(canvas(
                                        move |_, _, _| {},
                                        move |_, _, _, _| *status_painted.borrow_mut() = true,
                                    ))
                                    .into_any_element()
                            }),
                            Some(div().w(px(18.)).h(px(14.)).into_any_element()),
                        )),
                )
            }
        }

        let title_width =
            |compact: bool, hovered: bool, cx: &mut gpui::TestAppContext| -> (Pixels, bool) {
                let status_painted = std::rc::Rc::new(std::cell::RefCell::new(false));
                let window = cx.open_window(gpui::size(px(ROW_WIDTH), px(120.)), |_, _| RowProbe {
                    compact,
                    status_painted: status_painted.clone(),
                });
                cx.run_until_parked();
                let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
                if hovered {
                    visual.simulate_mouse_move(
                        point(px(ROW_WIDTH / 2.), px(60.)),
                        None,
                        gpui::Modifiers::default(),
                    );
                    visual.run_until_parked();
                }
                *status_painted.borrow_mut() = false;
                visual.update(|window, cx| window.draw(cx).clear(cx));
                let width = visual
                    .debug_bounds("probe-title")
                    .expect("the title should have been rendered")
                    .size
                    .width;
                (width, *status_painted.borrow())
            };

        // A compact row has no status label, so the only thing between the title
        // and the time column would be the hidden pin slot. 1.5.1 spent 18px plus
        // one gap on it, leaving 244px here; the pin is now drawn over the time
        // instead, so the title keeps 22px more.
        let compact_title = px(ROW_WIDTH - COMPACT_TIME_WIDTH - GAP);
        assert_eq!(title_width(true, false, cx).0, compact_title);
        assert_eq!(
            title_width(true, true, cx).0,
            compact_title,
            "the pin overlays the time column, so hovering must not move the title"
        );
        // A non-compact row keeps its status label in flow and the pin covers it.
        let (expanded_title, expanded_status_painted) = title_width(false, false, cx);
        assert_eq!(expanded_title, px(ROW_WIDTH - CORNER_WIDTH - GAP));
        assert!(
            expanded_status_painted,
            "the status label must paint on a non-hovered expanded row"
        );
        let (hovered_title, hovered_status_painted) = title_width(false, true, cx);
        assert_eq!(
            hovered_title,
            px(ROW_WIDTH - CORNER_WIDTH - GAP),
            "hovering swaps the label for the pin without reflowing the title"
        );
        assert!(
            !hovered_status_painted,
            "the status label must give way to the pin on hover"
        );
    }
}
