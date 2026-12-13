use crate::multibuffer_hint::MultibufferHint;
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    Action, AnyElement, App, AppContext, AsyncWindowContext, Context, Entity, EventEmitter,
    FocusHandle, Focusable, Global, IntoElement, KeyContext, PromptButton, Render, ScrollHandle,
    SharedString, Subscription, Task, WeakEntity, Window, actions, img,
};
use i18n::t;
use notifications::status_toast::StatusToast;
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{SettingsStore, VsCodeSettingsSource};
use std::sync::Arc;

#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use ui::{
    Divider, KeyBinding, ParentElement as _, StatefulInteractiveElement,
    WithScrollbar as _, prelude::*, rems_from_px,
};

pub use workspace::welcome::ShowWelcome;
use workspace::welcome::WelcomePage;
use workspace::{
    AppState, Workspace, WorkspaceId,
    dock::DockPosition,
    item::{Item, ItemEvent},
    open_new, register_serializable_item, with_active_or_new_workspace,
};
use wu_actions::OpenOnboarding;

mod base_keymap_picker;
mod basics_page;
pub mod multibuffer_hint;
mod theme_preview;

/// Imports settings from Visual Studio Code.
#[derive(Copy, Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = wu)]
#[serde(deny_unknown_fields)]
pub struct ImportVsCodeSettings {
    #[serde(default)]
    pub skip_prompt: bool,
}

/// Imports settings from Cursor editor.
#[derive(Copy, Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = wu)]
#[serde(deny_unknown_fields)]
pub struct ImportCursorSettings {
    #[serde(default)]
    pub skip_prompt: bool,
}

pub const FIRST_OPEN: &str = "first_open";

#[cfg(target_os = "macos")]
pub(crate) const QUARANTINE_NOTICE_SHOWN: &str = "macos_quarantine_notice_shown";

#[cfg(target_os = "macos")]
pub(crate) static SHOW_QUARANTINE_NOTICE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
fn app_carries_quarantine_attribute() -> bool {
    let Ok(binary_path) = std::env::current_exe() else {
        zlog::error!("Could not determine the running binary path for quarantine detection");
        return false;
    };

    let mut candidates = vec![binary_path.as_path()];
    let mut ancestor = binary_path.as_path();
    while let Some(parent) = ancestor.parent() {
        if parent.extension().and_then(|extension| extension.to_str()) == Some("app") {
            candidates.push(parent);
            break;
        }
        ancestor = parent;
    }

    candidates.into_iter().any(|path| {
        match std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(path)
            .output()
        {
            Ok(output) => output.status.success(),
            Err(error) => {
                zlog::error!(
                    "Could not read the quarantine attribute on {}: {error}",
                    path.display()
                );
                false
            }
        }
    })
}

actions!(
    onboarding,
    [
        /// Finish the onboarding process.
        Finish,
        /// Resets the welcome screen hints to their initial state.
        ResetHints
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _cx| {
        workspace
            .register_action(|_workspace, _: &ResetHints, _, cx| MultibufferHint::set_count(0, cx));
    })
    .detach();

    cx.on_action(|_: &OpenOnboarding, cx| {
        with_active_or_new_workspace(cx, |workspace, window, cx| {
            workspace
                .with_local_workspace(window, cx, |workspace, window, cx| {
                    let existing = workspace
                        .active_pane()
                        .read(cx)
                        .items()
                        .find_map(|item| item.downcast::<Onboarding>());

                    if let Some(existing) = existing {
                        workspace.activate_item(&existing, true, true, window, cx);
                    } else {
                        let settings_page = Onboarding::new(workspace, cx);
                        workspace.add_item_to_active_pane(
                            Box::new(settings_page),
                            None,
                            true,
                            window,
                            cx,
                        )
                    }
                })
                .detach();
        });
    });

    cx.on_action(|_: &ShowWelcome, cx| {
        with_active_or_new_workspace(cx, |workspace, window, cx| {
            workspace
                .with_local_workspace(window, cx, |workspace, window, cx| {
                    let existing = workspace
                        .active_pane()
                        .read(cx)
                        .items()
                        .find_map(|item| item.downcast::<WelcomePage>());

                    if let Some(existing) = existing {
                        workspace.activate_item(&existing, true, true, window, cx);
                    } else {
                        let settings_page = cx
                            .new(|cx| WelcomePage::new(workspace.weak_handle(), false, window, cx));
                        workspace.add_item_to_active_pane(
                            Box::new(settings_page),
                            None,
                            true,
                            window,
                            cx,
                        )
                    }
                })
                .detach();
        });
    });

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|_workspace, action: &ImportVsCodeSettings, window, cx| {
            let fs = <dyn Fs>::global(cx);
            let action = *action;

            let workspace = cx.weak_entity();

            window
                .spawn(cx, async move |cx: &mut AsyncWindowContext| {
                    handle_import_vscode_settings(
                        workspace,
                        VsCodeSettingsSource::VsCode,
                        action.skip_prompt,
                        fs,
                        cx,
                    )
                    .await
                })
                .detach();
        });

        workspace.register_action(|_workspace, action: &ImportCursorSettings, window, cx| {
            let fs = <dyn Fs>::global(cx);
            let action = *action;

            let workspace = cx.weak_entity();

            window
                .spawn(cx, async move |cx: &mut AsyncWindowContext| {
                    handle_import_vscode_settings(
                        workspace,
                        VsCodeSettingsSource::Cursor,
                        action.skip_prompt,
                        fs,
                        cx,
                    )
                    .await
                })
                .detach();
        });
    })
    .detach();

    base_keymap_picker::init(cx);

    register_serializable_item::<Onboarding>(cx);
    register_serializable_item::<WelcomePage>(cx);
}

pub fn show_onboarding_view(app_state: Arc<AppState>, cx: &mut App) -> Task<anyhow::Result<()>> {
    #[cfg(target_os = "macos")]
    {
        let kvp = KeyValueStore::global(cx);
        let notice_already_shown = match kvp.read_kvp(QUARANTINE_NOTICE_SHOWN) {
            Ok(value) => value.is_some(),
            Err(error) => {
                zlog::error!("Could not read the quarantine notice flag: {error}");
                false
            }
        };
        let show_quarantine_notice = !notice_already_shown && app_carries_quarantine_attribute();
        SHOW_QUARANTINE_NOTICE.store(show_quarantine_notice, Ordering::Relaxed);
        if show_quarantine_notice {
            db::write_and_log(cx, move || async move {
                kvp.write_kvp(QUARANTINE_NOTICE_SHOWN.to_string(), "true".to_string())
                    .await
            });
        }
    }

    open_new(
        Default::default(),
        app_state,
        cx,
        |workspace, window, cx| {
            {
                workspace.toggle_dock(DockPosition::Left, window, cx);
                let onboarding_page = Onboarding::new(workspace, cx);
                workspace.add_item_to_center(Box::new(onboarding_page.clone()), window, cx);

                window.focus(&onboarding_page.focus_handle(cx), cx);

                cx.notify();
            };
            let kvp = KeyValueStore::global(cx);
            db::write_and_log(cx, move || async move {
                kvp.write_kvp(FIRST_OPEN.to_string(), "false".to_string())
                    .await
            });
        },
    )
}

struct Onboarding {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    _settings_subscription: Subscription,
}

impl Onboarding {
    fn new(workspace: &Workspace, cx: &mut App) -> Entity<Self> {
        let font_family_cache = theme::FontFamilyCache::global(cx);

        cx.new(|cx| {
            cx.spawn(async move |this, cx| {
                font_family_cache.prefetch(cx).await;
                this.update(cx, |_, cx| {
                    cx.notify();
                })
            })
            .detach();

            Self {
                workspace: workspace.weak_handle(),
                focus_handle: cx.focus_handle(),
                scroll_handle: ScrollHandle::new(),
                _settings_subscription: cx
                    .observe_global::<SettingsStore>(move |_, cx| cx.notify()),
            }
        })
    }

    fn on_finish(_: &Finish, _: &mut Window, cx: &mut App) {
        go_to_welcome_page(cx);
    }

    fn render_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        crate::basics_page::render_basics_page(cx).into_any_element()
    }
}

impl Render for Onboarding {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .image_cache(gpui::retain_all("onboarding-page"))
            .key_context({
                let mut ctx = KeyContext::new_with_defaults();
                ctx.add("Onboarding");
                ctx.add("menu");
                ctx
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(Self::on_finish)
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| {
                window.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| {
                window.focus_prev(cx);
                cx.notify();
            }))
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
            .child(
                div()
                    .id("page-content")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .min_w_0()
                            .max_w(rems_from_px(780_f32))
                            .w_full()
                            .mx_auto()
                            .p_12()
                            .gap_6()
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_4()
                                    .justify_between()
                                    .child(
                                        h_flex()
                                            .gap_4()
                                            .child(img("images/wu_icon.png").size(rems(2.5)).flex_none())
                                            .child(
                                                v_flex()
                                                    .child(
                                                        Headline::new(t!("Welcome to WuIDE"))
                                                            .size(HeadlineSize::Small),
                                                    )
                                                    .child(
                                                        Label::new(t!("The editor that doesn't get in your way"))
                                                            .color(Color::Muted)
                                                            .size(LabelSize::Small)
                                                            .italic(),
                                                    ),
                                            ),
                                    )
                                    .child({
                                        Button::new("finish_setup", t!("Finish Setup"))
                                            .style(ButtonStyle::Filled)
                                            .size(ButtonSize::Medium)
                                            .width(rems_from_px(200_f32))
                                            .key_binding(KeyBinding::for_action_in(
                                                &Finish,
                                                &self.focus_handle,
                                                cx,
                                            ))
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Finish.boxed_clone(), cx);
                                            })
                                    }),
                            )
                            .child(Divider::horizontal().color(ui::DividerColor::BorderVariant))
                            .child(self.render_page(cx)),
                    )
                    .track_scroll(&self.scroll_handle),
            )
    }
}

impl EventEmitter<ItemEvent> for Onboarding {}

impl Focusable for Onboarding {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for Onboarding {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        t!("Onboarding")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn can_split(&self) -> bool {
        true
    }

    fn clone_on_split(
        &self,
        _workspace_id: Option<WorkspaceId>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        Task::ready(Some(cx.new(|cx| Onboarding {
            workspace: self.workspace.clone(),
            scroll_handle: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _settings_subscription: cx.observe_global::<SettingsStore>(move |_, cx| cx.notify()),
        })))
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(workspace::item::ItemEvent)) {
        f(*event)
    }
}

fn go_to_welcome_page(cx: &mut App) {
    with_active_or_new_workspace(cx, |workspace, window, cx| {
        let Some((onboarding_id, onboarding_idx)) = workspace
            .active_pane()
            .read(cx)
            .items()
            .enumerate()
            .find_map(|(idx, item)| {
                let _ = item.downcast::<Onboarding>()?;
                Some((item.item_id(), idx))
            })
        else {
            return;
        };

        workspace.active_pane().update(cx, |pane, cx| {
            // Get the index here to get around the borrow checker
            let idx = pane.items().enumerate().find_map(|(idx, item)| {
                let _ = item.downcast::<WelcomePage>()?;
                Some(idx)
            });

            if let Some(idx) = idx {
                pane.activate_item(idx, true, true, window, cx);
            } else {
                let item = Box::new(
                    cx.new(|cx| WelcomePage::new(workspace.weak_handle(), false, window, cx)),
                );
                pane.add_item(item, true, true, Some(onboarding_idx), window, cx);
            }

            pane.remove_item(onboarding_id, false, false, window, cx);
        });
    });
}

fn settings_import_failure_toast(cx: &mut App) -> Entity<StatusToast> {
    StatusToast::new(
        t!("Failed to import settings. See log for details"),
        cx,
        |this, _| {
            this.icon(
                Icon::new(IconName::Close)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .action(t!("Open Log"), |window, cx| {
                window.dispatch_action(workspace::OpenLog.boxed_clone(), cx)
            })
            .dismiss_button(true)
        },
    )
}

fn keybindings_import_failure_toast(cx: &mut App) -> Entity<StatusToast> {
    StatusToast::new(
        t!("Failed to import keybindings. See log for details"),
        cx,
        |this, _| {
            this.icon(
                Icon::new(IconName::Close)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .action(t!("Open Log"), |window, cx| {
                window.dispatch_action(workspace::OpenLog.boxed_clone(), cx)
            })
            .dismiss_button(true)
        },
    )
}

pub async fn handle_import_vscode_settings(
    workspace: WeakEntity<Workspace>,
    source: VsCodeSettingsSource,
    skip_prompt: bool,
    fs: Arc<dyn Fs>,
    cx: &mut AsyncWindowContext,
) {
    use util::truncate_and_remove_front;

    let vscode_settings =
        match settings::VsCodeSettings::load_user_settings(source, fs.clone()).await {
            Ok(vscode_settings) => vscode_settings,
            Err(error) => {
                if !error.is_missing() {
                    // The file exists but does not load. This is the failure the
                    // user must see, not a keybindings-only setup.
                    zlog::error!("Failed to load {source} settings: {error:?}");
                    workspace
                        .update_in(cx, |workspace, _, cx| {
                            workspace.toggle_status_toast(settings_import_failure_toast(cx), cx);
                        })
                        .ok();
                    return;
                }

                // The two files are independent: a user can have
                // `keybindings.json` without `settings.json`, and those
                // keybindings must still come across. Only report a missing
                // settings file when there is no keybindings file either.
                zlog::info!("No {source} settings file to import");
                let found_keybindings =
                    import_vscode_keybindings(workspace, source, skip_prompt, fs, cx, false).await;
                if !found_keybindings {
                    let _ = cx.prompt(
                        gpui::PromptLevel::Info,
                        &t!(
                            "Could not find or load a {source} settings file",
                            source = source
                        ),
                        None,
                        &[PromptButton::ok(t!("OK"))],
                    );
                }
                return;
            }
        };

    if !skip_prompt {
        let prompt = cx.prompt(
            gpui::PromptLevel::Warning,
            &t!(
                "Importing {source} settings may overwrite your existing settings. Will import settings from {path}",
                source = vscode_settings.source,
                path = truncate_and_remove_front(&vscode_settings.path.to_string_lossy(), 128),
            ),
            None,
            &[
                PromptButton::new(t!("Import")),
                PromptButton::cancel(t!("Cancel")),
            ],
        );
        let result = cx.spawn(async move |_| prompt.await.ok()).await;
        if result != Some(0) {
            return;
        }
    };

    let Ok(result_channel) = cx.update(|_, cx| {
        let source = vscode_settings.source;
        let path = vscode_settings.path.clone();
        let result_channel = cx
            .global::<SettingsStore>()
            .import_vscode_settings(fs.clone(), vscode_settings);
        zlog::info!("Imported {source} settings from {}", path.display());
        result_channel
    }) else {
        return;
    };

    let result = result_channel.await;
    let settings_imported = result.is_ok();
    workspace
        .update_in(cx, |workspace, _, cx| match result {
            Ok(_) => {
                let confirmation_toast = StatusToast::new(
                    t!(
                        "Your {source} settings were successfully imported.",
                        source = source
                    ),
                    cx,
                    |this, _| {
                        this.icon(
                            Icon::new(IconName::Check)
                                .size(IconSize::Small)
                                .color(Color::Success),
                        )
                        .dismiss_button(true)
                    },
                );
                SettingsImportState::update(cx, |state, _| match source {
                    VsCodeSettingsSource::VsCode => {
                        state.vscode = true;
                    }
                    VsCodeSettingsSource::Cursor => {
                        state.cursor = true;
                    }
                });
                workspace.toggle_status_toast(confirmation_toast, cx);
            }
            Err(_) => workspace.toggle_status_toast(settings_import_failure_toast(cx), cx),
        })
        .ok();

    if settings_imported {
        import_vscode_keybindings(workspace, source, skip_prompt, fs, cx, true).await;
    }
}

/// Imports the keybindings of the same editor.
///
/// The imported sections are appended to the user keymap, so bindings the user
/// already has keep working, and the file watcher applies the new keymap
/// without a restart.
///
/// `settings_imported` only changes the wording of the prompt and whether an
/// empty result is reported: this also runs when there was no settings file.
/// Returns false when the editor has no keybindings file at all.
async fn import_vscode_keybindings(
    workspace: WeakEntity<Workspace>,
    source: VsCodeSettingsSource,
    skip_prompt: bool,
    fs: Arc<dyn Fs>,
    cx: &mut AsyncWindowContext,
    settings_imported: bool,
) -> bool {
    let keybindings = match settings::VsCodeKeybindings::load(source, fs.clone()).await {
        Ok(keybindings) => keybindings,
        Err(error) => {
            if error.is_missing() {
                zlog::info!("No {source} keybindings to import: {error:?}");
                return false;
            }

            // The file exists but does not load. Report it, so the settings
            // success toast is not the only thing the user sees.
            zlog::error!("Failed to load {source} keybindings: {error:?}");
            workspace
                .update_in(cx, |workspace, _, cx| {
                    workspace.toggle_status_toast(keybindings_import_failure_toast(cx), cx);
                })
                .ok();
            return true;
        }
    };

    let import = keybindings.translate();
    for unmapped in &import.unmapped {
        zlog::info!("Skipped {source} keybinding {unmapped}");
    }

    let binding_count = import.binding_count();
    let skipped = import.unmapped.len();

    if binding_count == 0 {
        // Nothing came across. After a settings import this stays quiet, as it
        // did before. Without a settings import it is the whole result, so say
        // it instead of leaving the user with no feedback.
        if !settings_imported {
            workspace
                .update_in(cx, |workspace, _, cx| {
                    let toast = StatusToast::new(
                        t!(
                            "No {source} keybindings could be imported; see the log for details",
                            source = source
                        ),
                        cx,
                        |this, _| {
                            this.icon(
                                Icon::new(IconName::Close)
                                    .size(IconSize::Small)
                                    .color(Color::Error),
                            )
                            .dismiss_button(true)
                        },
                    );
                    workspace.toggle_status_toast(toast, cx);
                })
                .ok();
        }
        return true;
    }

    if !skip_prompt {
        let prompt = cx.prompt(
            gpui::PromptLevel::Info,
            &if settings_imported {
                t!(
                    "Import {count} keybindings from {source} as well?",
                    count = binding_count,
                    source = source
                )
            } else {
                t!(
                    "Import {count} keybindings from {source}?",
                    count = binding_count,
                    source = source
                )
            },
            None,
            &[
                PromptButton::new(t!("Import")),
                PromptButton::cancel(t!("Cancel")),
            ],
        );
        let result = cx.spawn(async move |_| prompt.await.ok()).await;
        if result != Some(0) {
            return true;
        }
    }

    let result = settings::import_vscode_keybindings(fs, &import).await;
    if let Err(error) = &result {
        zlog::error!("Failed to import {source} keybindings: {error:?}");
    }

    workspace
        .update_in(cx, |workspace, _, cx| match result {
            Ok(()) => {
                let message = if skipped == 0 {
                    t!(
                        "Imported {count} keybindings from {source}.",
                        count = binding_count,
                        source = source
                    )
                } else {
                    t!(
                        "Imported {count} keybindings from {source}. {skipped} had no Wu equivalent; see the log for details.",
                        count = binding_count,
                        source = source,
                        skipped = skipped
                    )
                };
                let toast = StatusToast::new(message, cx, |this, _| {
                    this.icon(
                        Icon::new(IconName::Check)
                            .size(IconSize::Small)
                            .color(Color::Success),
                    )
                    .dismiss_button(true)
                });
                workspace.toggle_status_toast(toast, cx);
            }
            Err(_) => {
                workspace.toggle_status_toast(keybindings_import_failure_toast(cx), cx)
            }
        })
        .ok();

    true
}

#[derive(Default, Copy, Clone)]
pub struct SettingsImportState {
    pub cursor: bool,
    pub vscode: bool,
}

impl Global for SettingsImportState {}

impl SettingsImportState {
    pub fn global(cx: &App) -> Self {
        cx.try_global().cloned().unwrap_or_default()
    }
    pub fn update<R>(cx: &mut App, f: impl FnOnce(&mut Self, &mut App) -> R) -> R {
        cx.update_default_global(f)
    }
}

impl workspace::SerializableItem for Onboarding {
    fn serialized_item_kind() -> &'static str {
        "OnboardingPage"
    }

    fn cleanup(
        workspace_id: workspace::WorkspaceId,
        alive_items: Vec<workspace::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> gpui::Task<gpui::Result<()>> {
        workspace::delete_unloaded_items(
            alive_items,
            workspace_id,
            "onboarding_pages",
            &persistence::OnboardingPagesDb::global(cx),
            cx,
        )
    }

    fn deserialize(
        _project: Entity<project::Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: workspace::WorkspaceId,
        item_id: workspace::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Task<gpui::Result<Entity<Self>>> {
        let db = persistence::OnboardingPagesDb::global(cx);
        window.spawn(cx, async move |cx| {
            if let Some(_) = db.get_onboarding_page(item_id, workspace_id)? {
                workspace.update(cx, |workspace, cx| Onboarding::new(workspace, cx))
            } else {
                Err(anyhow::anyhow!("No onboarding page to deserialize"))
            }
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: workspace::ItemId,
        _closing: bool,
        cx: &mut ui::Context<Self>,
    ) -> Option<gpui::Task<gpui::Result<()>>> {
        let workspace_id = workspace.database_id()?;

        let db = persistence::OnboardingPagesDb::global(cx);
        Some(
            cx.background_spawn(
                async move { db.save_onboarding_page(item_id, workspace_id).await },
            ),
        )
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        event == &ItemEvent::UpdateTab
    }
}

mod persistence {
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use workspace::WorkspaceDb;

    pub struct OnboardingPagesDb(ThreadSafeConnection);

    impl Domain for OnboardingPagesDb {
        const NAME: &str = stringify!(OnboardingPagesDb);

        const MIGRATIONS: &[&str] = &[
            sql!(
                        CREATE TABLE onboarding_pages (
                            workspace_id INTEGER,
                            item_id INTEGER UNIQUE,
                            page_number INTEGER,

                            PRIMARY KEY(workspace_id, item_id),
                            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                            ON DELETE CASCADE
                        ) STRICT;
            ),
            sql!(
                        CREATE TABLE onboarding_pages_2 (
                            workspace_id INTEGER,
                            item_id INTEGER UNIQUE,

                            PRIMARY KEY(workspace_id, item_id),
                            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                            ON DELETE CASCADE
                        ) STRICT;
                        INSERT INTO onboarding_pages_2 SELECT workspace_id, item_id FROM onboarding_pages;
                        DROP TABLE onboarding_pages;
                        ALTER TABLE onboarding_pages_2 RENAME TO onboarding_pages;
            ),
        ];
    }

    db::static_connection!(OnboardingPagesDb, [WorkspaceDb]);

    impl OnboardingPagesDb {
        query! {
            pub async fn save_onboarding_page(
                item_id: workspace::ItemId,
                workspace_id: workspace::WorkspaceId
            ) -> Result<()> {
                INSERT OR REPLACE INTO onboarding_pages(item_id, workspace_id)
                VALUES (?, ?)
            }
        }

        query! {
            pub fn get_onboarding_page(
                item_id: workspace::ItemId,
                workspace_id: workspace::WorkspaceId
            ) -> Result<Option<workspace::ItemId>> {
                SELECT item_id
                FROM onboarding_pages
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}
