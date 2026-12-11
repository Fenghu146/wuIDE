use super::*;

impl ChatView {
    pub(super) fn check_first_run_setup(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn dismiss_first_run_setup(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn render_first_run_setup_prompt(&self, cx: &Context<Self>) -> Option<AnyElement> {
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
}
