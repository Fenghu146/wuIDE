use super::*;
use crate::chat_style::{
    agent_icon_name, bookmark_icon, flavour_word, format_elapsed, gradient_spinner, mix,
};
use gpui::{
    ContentMask, FillOptions, FillRule, Hsla, PathBuilder, PathStyle, Point, TextAlign, TextRun,
    Transformation, radians,
};
use i18n::tc;
use markdown::MarkdownOptions;
use ui::ContextMenuEntry;

impl ChatView {
    pub(super) fn render_turn(&mut self, turn_index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
                            icon(bookmark_icon(saved), 14.)
                                .text_color(if saved { accent(cx) } else { muted }),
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
                                                // Keep the standard selection check at the start.
                                                .custom_icon_path(SharedString::from(
                                                    agent_icon_name(kind).path(),
                                                ))
                                                .icon_position(IconPosition::End)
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
pub(super) struct ClippedLines {
    pub(super) lines: Vec<String>,
    pub(super) hidden: usize,
}

fn wrapped_line_count(line: &str, columns: usize) -> usize {
    line.chars().count().div_ceil(columns).max(1)
}

pub(super) fn clip_lines(text: &str, columns: usize, max_lines: usize) -> ClippedLines {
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

pub(super) fn plain_code_block_renderer() -> CodeBlockRenderer {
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

pub(super) fn tool_icon(call: &ToolCall) -> IconName {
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
