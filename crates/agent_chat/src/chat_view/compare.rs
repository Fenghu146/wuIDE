use super::*;
use super::messages::{plain_code_block_renderer, tool_icon};

impl ChatView {
    pub(super) fn key_context(&self) -> KeyContext {
        let mut context = KeyContext::default();
        context.add("AgentChat");
        context
    }

    pub(super) fn gutter(&self) -> f32 {
        if self.docked { SPACE_LG } else { SIDE_GUTTER }
    }

    pub(super) fn first_row_inset(&self) -> f32 {
        if self.subagent.is_some() {
            SPACE_LG
        } else {
            SPACE_LG + FIRST_ROW_BREATHING_ROOM
        }
    }

    pub(super) fn compare_prompt_for_turn(&self, turn_index: usize, cx: &App) -> Option<Prompt> {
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

    pub(super) fn render_compare_columns(&self, cx: &Context<Self>) -> impl IntoElement {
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
}
