use std::sync::Arc;

use auto_update::{AutoUpdateStatus, AutoUpdater, digest_preview, release_notes_url};
use gpui::{
    App, DismissEvent, EventEmitter, FocusHandle, Focusable, TaskExt, Window, actions,
    prelude::*,
};
use i18n::t;
use release_channel::ReleaseChannel;
use semver::Version;
use ui::{AnnouncementToast, ButtonLink, CopyButton, ListBulletItem, prelude::*};
use workspace::{
    Workspace,
    notifications::{
        Notification, NotificationId, SuppressEvent, show_app_notification,
        simple_message_notification::MessageNotification,
    },
};
use wu_actions::ShowUpdateNotification;

mod whats_new;

pub use whats_new::{ShowWhatsNew, WhatsNew};

actions!(
    auto_update,
    [
        /// Opens the release notes for the current version in a new tab.
        ViewReleaseNotesLocally
    ]
);

pub fn init(cx: &mut App) {
    notify_if_app_was_updated(cx);
    notify_when_update_available(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        workspace.register_action(|workspace, _: &ViewReleaseNotesLocally, window, cx| {
            view_release_notes_locally(workspace, window, cx);
        });

        if matches!(ReleaseChannel::global(cx), ReleaseChannel::Dev) {
            workspace.register_action(|_workspace, _: &ShowUpdateNotification, _window, cx| {
                show_update_notification(cx);
            });
        }
    })
    .detach();
}

fn view_release_notes_locally(
    _workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(url) = release_notes_url(cx) {
        cx.open_url(&url);
    }
}

#[derive(Clone)]
struct AnnouncementContent {
    heading: SharedString,
    description: SharedString,
    bullet_items: Vec<SharedString>,
    primary_action_label: SharedString,
    secondary_action_label: SharedString,
    primary_action_url: Option<SharedString>,
    primary_action_callback: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    secondary_action_url: Option<SharedString>,
    on_dismiss: Option<Arc<dyn Fn(&mut App) + Send + Sync>>,
}

fn announcement_for_version(_version: &Version, _cx: &App) -> Option<AnnouncementContent> {
    None
}

struct AnnouncementToastNotification {
    focus_handle: FocusHandle,
    content: AnnouncementContent,
}

impl AnnouncementToastNotification {
    fn new(content: AnnouncementContent, cx: &mut App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content,
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if let Some(on_dismiss) = &self.content.on_dismiss {
            on_dismiss(cx);
        }
    }
}

impl Focusable for AnnouncementToastNotification {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for AnnouncementToastNotification {}
impl EventEmitter<SuppressEvent> for AnnouncementToastNotification {}
impl Notification for AnnouncementToastNotification {}

impl Render for AnnouncementToastNotification {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        AnnouncementToast::new()
            .heading(self.content.heading.clone())
            .description(self.content.description.clone())
            .bullet_items(
                self.content
                    .bullet_items
                    .iter()
                    .map(|item| ListBulletItem::new(item.clone())),
            )
            .primary_action_label(self.content.primary_action_label.clone())
            .secondary_action_label(self.content.secondary_action_label.clone())
            .primary_on_click(cx.listener({
                let url = self.content.primary_action_url.clone();
                let callback = self.content.primary_action_callback.clone();
                move |this, _, window, cx| {
                    if let Some(callback) = &callback {
                        callback(window, cx);
                    }
                    if let Some(url) = &url {
                        cx.open_url(url);
                    }
                    this.dismiss(cx);
                }
            }))
            .secondary_on_click(cx.listener({
                let url = self.content.secondary_action_url.clone();
                move |_, _, _window, cx| {
                    if let Some(url) = &url {
                        cx.open_url(url);
                    }
                }
            }))
            .dismiss_on_click(cx.listener(|this, _, _window, cx| {
                this.dismiss(cx);
            }))
    }
}

struct UpdateNotification;

struct UpdateAvailableNotification;

/// Announces a release that an automatic check found, and only downloads it
/// once the user asks for it.
fn notify_when_update_available(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut announced_version: Option<Version> = None;
    cx.observe(&updater, move |updater, cx| {
        let status = updater.read(cx).status();
        let AutoUpdateStatus::Available {
            version,
            digest,
            release_url,
        } = status
        else {
            return;
        };
        // Polling runs every few hours; the same release must not be announced
        // twice in a session, not even after the toast was dismissed.
        if announced_version.as_ref() == Some(&version) {
            return;
        }
        announced_version = Some(version.clone());
        show_update_available(version, digest, release_url, cx);
    })
    .detach();
}

fn show_update_available(
    version: Version,
    digest: Option<String>,
    release_url: Option<String>,
    cx: &mut App,
) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };
    let updater = updater.downgrade();
    let app_name = ReleaseChannel::global(cx).display_name();
    let message = t!(
        "{app_name} {version} is available. Download and install it now?",
        app_name = app_name,
        version = version
    );
    let digest_metadata = digest.map(|digest| {
        (
            t!("Release digest: {digest}", digest = digest_preview(&digest)),
            digest,
        )
    });
    let release_url = release_url.map(SharedString::from);
    let has_metadata = digest_metadata.is_some() || release_url.is_some();
    let disclaimer = t!(
        "GitHub computes this digest from the release asset it hosts. It confirms your download matches that file. A verified signed manifest additionally proves who built the release; when one is absent or cannot be verified, publisher identity is not proven."
    );

    show_app_notification(
        NotificationId::unique::<UpdateAvailableNotification>(),
        cx,
        move |cx| {
            let message = message.clone();
            let digest_metadata = digest_metadata.clone();
            let release_url = release_url.clone();
            let disclaimer = disclaimer.clone();
            cx.new(|cx| {
                MessageNotification::new_from_builder(cx, move |_, _| {
                    v_flex()
                        .gap_1()
                        .child(Label::new(message.clone()))
                        .when(has_metadata, |content| {
                            content.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .when_some(
                                                digest_metadata.clone(),
                                                |row, (preview, full_digest)| {
                                                    row.child(
                                                        Label::new(preview).size(LabelSize::Small),
                                                    )
                                                    .child(
                                                        CopyButton::new(
                                                            "update-available-digest",
                                                            full_digest,
                                                        )
                                                        .tooltip_label(t!("Copy full digest")),
                                                    )
                                                },
                                            )
                                            .when_some(release_url.clone(), |row, url| {
                                                row.child(
                                                    ButtonLink::new(url.clone(), url)
                                                        .label_size(LabelSize::Small),
                                                )
                                            }),
                                    )
                                    .child(
                                        Label::new(disclaimer.clone())
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    ),
                            )
                        })
                        .into_any_element()
                })
                .primary_message(t!("Download and Install"))
                .primary_on_click({
                    let updater = updater.clone();
                    move |_window, cx| {
                        if let Some(updater) = updater.upgrade() {
                            updater.update(cx, |updater, cx| updater.install_available_update(cx));
                        }
                        cx.emit(DismissEvent);
                    }
                })
                .secondary_message(t!("Skip This Version"))
                .secondary_on_click({
                    let updater = updater.clone();
                    let version = version.clone();
                    move |_window, cx| {
                        if let Some(updater) = updater.upgrade() {
                            updater.update(cx, |updater, cx| {
                                updater.skip_version(&version, cx).detach_and_log_err(cx);
                            });
                        }
                        cx.emit(DismissEvent);
                    }
                })
                .show_suppress_button(false)
            })
        },
    );
}

fn show_update_notification(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut version = updater.read(cx).current_version();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    let app_name = ReleaseChannel::global(cx).display_name();

    if let Some(content) = announcement_for_version(&version, cx) {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| cx.new(|cx| AnnouncementToastNotification::new(content.clone(), cx)),
        );
    } else {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| {
                let workspace_handle = cx.entity().downgrade();
                let message = t!(
                    "Updated to {app_name} {version}",
                    app_name = app_name,
                    version = version
                );
                cx.new(|cx| {
                    MessageNotification::new(message, cx)
                        .primary_message(t!("View Release Notes"))
                        .primary_on_click(move |window, cx| {
                            if let Some(workspace) = workspace_handle.upgrade() {
                                workspace.update(cx, |workspace, cx| {
                                    crate::view_release_notes_locally(workspace, window, cx);
                                })
                            }
                            cx.emit(DismissEvent);
                        })
                        .show_suppress_button(false)
                })
            },
        );
    }
}

/// Shows a notification across all workspaces if an update was previously automatically installed
/// and this notification had not yet been shown.
pub fn notify_if_app_was_updated(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let should_show_notification = updater.read(cx).should_show_update_notification(cx);

    cx.spawn(async move |cx| {
        let should_show_notification = should_show_notification.await?;

        if should_show_notification {
            cx.update(|cx| {
                show_update_notification(cx);
                updater.update(cx, |updater, cx| {
                    updater
                        .set_should_show_update_notification(false, cx)
                        .detach_and_log_err(cx);
                });
            });
        }
        anyhow::Ok(())
    })
    .detach();
}
