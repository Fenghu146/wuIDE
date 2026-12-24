use super::{ChatView, ui};
use crate::{
    chat_style::{accent, ink, popover_card},
    checkpoint::TurnCheckpoint,
    session::{ContextSnapshot, Entry, TurnUsage},
};
use agent_harness::ToolCall;
use gpui::{
    Anchor, AnyElement, Context, IntoElement, ListOffset, ParentElement, PromptButton, PromptLevel,
    SharedString, Styled, Window, anchored, deferred, div, px,
};
use i18n::t;
use ui::{Tooltip, prelude::*};

const MIN_CONTAINER_WIDTH: f32 = 768.;
const PREVIEW_PROMPT_CHARS: usize = 160;
const PREVIEW_REPLY_CHARS: usize = 200;
const TICK_SLOT: f32 = 10.;
const TICK_GAP: f32 = 3.;
const RAIL_VERTICAL_MARGIN: f32 = 24.;
const MAX_RAIL_TICKS: usize = 12;
const READING_INSET: f32 = 16.;
const TIMELINE_MIN_CONTAINER_WIDTH: f32 = 900.;
const TIMELINE_RAIL_WIDTH: f32 = 26.;
const TIMELINE_MARKER_SLOT: f32 = 16.;
const TIMELINE_MARKER_GAP: f32 = 3.;
const MAX_TIMELINE_MARKERS: usize = 16;

#[derive(Clone)]
enum TimelineMarkerKind {
    Turn {
        prompt: String,
        usage: Option<TurnUsage>,
        /// The turn this marker stands for, counted from zero.
        turn: usize,
        /// Present once the checkpoint before this turn has been taken.
        checkpoint: Option<TurnCheckpoint>,
    },
    Tool {
        name: String,
    },
    Snapshot {
        snapshot: ContextSnapshot,
    },
}

#[derive(Clone)]
struct TimelineMarker {
    at: i64,
    entry_index: Option<usize>,
    kind: TimelineMarkerKind,
}

struct Tick {
    entry_index: usize,
    prompt: String,
    reply: Option<String>,
}

fn clip(text: &str, max: usize) -> String {
    let line = agent_harness::view::single_line(text);
    if line.chars().count() <= max {
        return line;
    }
    let mut clipped: String = line.chars().take(max - 1).collect();
    clipped.push('…');
    clipped
}

fn ticks(entries: &[Entry], cx: &gpui::App) -> Vec<Tick> {
    let mut ticks: Vec<Tick> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::User {
                text, attachments, ..
            } => ticks.push(Tick {
                entry_index: index,
                prompt: if text.trim().is_empty() && !attachments.is_empty() {
                    t!("Attached images").to_string()
                } else {
                    clip(text, PREVIEW_PROMPT_CHARS)
                },
                reply: None,
            }),
            Entry::Assistant { markdown, .. } => {
                if let Some(tick) = ticks.last_mut()
                    && tick.reply.is_none()
                {
                    let source = markdown.read(cx).source();
                    if !source.trim().is_empty() {
                        tick.reply = Some(clip(source, PREVIEW_REPLY_CHARS));
                    }
                }
            }
            _ => {}
        }
    }
    ticks
}

fn rail_slots(height: f32) -> usize {
    let usable = (height - 2. * RAIL_VERTICAL_MARGIN).max(TICK_SLOT);
    (((usable + TICK_GAP) / (TICK_SLOT + TICK_GAP)).floor() as usize).clamp(1, MAX_RAIL_TICKS)
}

fn tick_buckets(count: usize, capacity: usize) -> Vec<(usize, usize)> {
    if count == 0 {
        return Vec::new();
    }
    let capacity = capacity.clamp(1, count);
    (0..capacity)
        .map(|bucket| (bucket * count / capacity, (bucket + 1) * count / capacity))
        .collect()
}

fn tool_name(call: &ToolCall) -> String {
    match call {
        ToolCall::Exec { .. } => "Exec",
        ToolCall::ReadFile { .. } => "ReadFile",
        ToolCall::WriteFile { .. } => "WriteFile",
        ToolCall::EditFile { .. } => "EditFile",
        ToolCall::ApplyPatch { .. } => "ApplyPatch",
        ToolCall::Search { .. } => "Search",
        ToolCall::Glob { .. } => "Glob",
        ToolCall::WebFetch { .. } => "WebFetch",
        ToolCall::WebSearch { .. } => "WebSearch",
        ToolCall::Todo { .. } => "Todo",
        ToolCall::Mcp { tool, .. } => tool.as_str(),
        ToolCall::Unknown { name, .. } => name.as_str(),
    }
    .to_string()
}

fn timeline_markers(
    entries: &[Entry],
    snapshots: &[ContextSnapshot],
    usages: &[TurnUsage],
    checkpoints: &[TurnCheckpoint],
) -> Vec<TimelineMarker> {
    let mut markers = Vec::new();
    let mut last_at = 0;
    let mut turn = 0;
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::User { text, at, .. } => {
                last_at = *at;
                markers.push(TimelineMarker {
                    at: *at,
                    entry_index: Some(index),
                    kind: TimelineMarkerKind::Turn {
                        prompt: clip(text, PREVIEW_PROMPT_CHARS),
                        usage: usages.iter().find(|usage| usage.turn == turn).cloned(),
                        turn,
                        checkpoint: checkpoints
                            .iter()
                            .find(|checkpoint| checkpoint.turn == turn)
                            .cloned(),
                    },
                });
                turn += 1;
            }
            Entry::Assistant { at, .. } => {
                if *at > 0 {
                    last_at = *at;
                }
            }
            Entry::Tool(tool) => markers.push(TimelineMarker {
                at: last_at,
                entry_index: Some(index),
                kind: TimelineMarkerKind::Tool {
                    name: tool_name(&tool.call),
                },
            }),
            _ => {}
        }
    }
    for snapshot in snapshots {
        markers.push(TimelineMarker {
            at: snapshot.captured_at,
            entry_index: None,
            kind: TimelineMarkerKind::Snapshot {
                snapshot: snapshot.clone(),
            },
        });
    }
    markers.sort_by_key(|marker| marker.at);
    markers
}

fn timeline_slots(height: f32) -> usize {
    let usable = (height - 2. * RAIL_VERTICAL_MARGIN).max(TIMELINE_MARKER_SLOT);
    (((usable + TIMELINE_MARKER_GAP) / (TIMELINE_MARKER_SLOT + TIMELINE_MARKER_GAP)).floor()
        as usize)
        .clamp(1, MAX_TIMELINE_MARKERS)
}

fn snapshot_card(kind: &TimelineMarkerKind, cx: &gpui::App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let card = popover_card(cx).w(px(360.)).p(px(10.)).gap(px(6.));
    let TimelineMarkerKind::Snapshot { snapshot } = kind else {
        return card.into_any_element();
    };
    let title: SharedString = if snapshot.before_tokens.is_some() {
        if snapshot.manual {
            t!("Manual compaction")
        } else {
            t!("Automatic compaction")
        }
    } else {
        t!("Context snapshot")
    };
    let mut card = card.child(
        div()
            .text_size(ui(12.))
            .text_color(colors.text)
            .child(title),
    );
    if let Some(before) = snapshot.before_tokens {
        card = card.child(
            div()
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(t!("Before: {tokens} tokens", tokens = before)),
        );
    }
    if let Some(tokens) = snapshot.tokens {
        card = card.child(
            div()
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(t!("Now: {tokens} tokens", tokens = tokens)),
        );
    }
    if snapshot.is_tombstone() {
        let label = if snapshot.before_tokens.is_some() {
            t!("Compacted here")
        } else {
            t!("Snapshot recorded here")
        };
        return card
            .child(
                div()
                    .text_size(ui(11.))
                    .text_color(colors.text_muted)
                    .child(label),
            )
            .into_any_element();
    }
    if !snapshot.retained.is_empty() {
        card = card.child(
            div()
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(t!("Kept")),
        );
        for item in &snapshot.retained {
            card = card.child(
                div()
                    .text_size(ui(11.))
                    .text_color(colors.text)
                    .child(format!("{:?}: {}", item.kind, item.summary)),
            );
        }
    }
    if !snapshot.active_files.is_empty() {
        card = card.child(
            div()
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(t!("Active files")),
        );
        for file in snapshot.active_files.iter().take(8) {
            card = card.child(
                div()
                    .text_size(ui(11.))
                    .text_color(colors.text)
                    .child(file.clone()),
            );
        }
    }
    if let Some(branch) = &snapshot.branch {
        card = card.child(
            h_flex()
                .gap(px(4.))
                .text_size(ui(11.))
                .text_color(colors.text_muted)
                .child(t!("Branch"))
                .child(branch.clone()),
        );
    }
    card.into_any_element()
}

impl ChatView {
    fn jump_to_entry(&mut self, entry_index: usize, cx: &mut Context<Self>) {
        let Some(turn_index) = self
            .turns
            .iter()
            .position(|turn| turn.user == Some(entry_index))
        else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix: turn_index,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    fn active_tick(&self, ticks: &[Tick]) -> Option<usize> {
        let reading_line = self.scroll_top() + px(READING_INSET + 0.5);
        let top_turn = (0..self.turns.len())
            .take_while(|index| self.list.offset_for_item(*index) <= reading_line)
            .last()?;
        let last_entry = self.turns[top_turn].user.or_else(|| self.turns[top_turn].items.first().copied())?;
        Some(
            ticks
                .iter()
                .rposition(|tick| tick.entry_index <= last_entry)
                .unwrap_or(0),
        )
    }

    pub(super) fn render_outline(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let container = self.container_bounds.get()?;
        if f32::from(container.size.width) < MIN_CONTAINER_WIDTH {
            return None;
        }
        let ticks = ticks(self.entries(cx), cx);
        if ticks.len() < 2 {
            return None;
        }
        let colors = cx.theme().colors();
        let active = self.active_tick(&ticks);
        let buckets = tick_buckets(ticks.len(), rail_slots(f32::from(container.size.height)));
        let active_bucket = active.and_then(|active| {
            buckets
                .iter()
                .position(|(start, end)| active >= *start && active < *end)
        });
        let hovered = self.outline_hover;
        let rest_color = ink(0.16, cx);
        let lit_color = colors.text.opacity(0.8);
        Some(
            v_flex()
                .absolute()
                .left(px(16.))
                .top_0()
                .bottom_0()
                .w(px(26.))
                .items_start()
                .justify_center()
                .gap(px(TICK_GAP))
                .children(buckets.into_iter().enumerate().map(|(bucket, (start, end))| {
                    let representative = active
                        .filter(|active| *active >= start && *active < end)
                        .unwrap_or(start);
                    let tick = &ticks[representative];
                    let entry_index = tick.entry_index;
                    let bucket_len = end - start;
                    let is_hovered = hovered == Some(bucket);
                    let is_active = active_bucket == Some(bucket);
                    let preview_prompt: SharedString = tick.prompt.clone().into();
                    let preview_reply = tick.reply.clone().map(SharedString::from);
                    div()
                        .id(("agent-outline", bucket))
                        .relative()
                        .h(px(TICK_SLOT))
                        .w_full()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(
                            div()
                                .h(px(2.))
                                .w(px(if is_hovered { 20. } else { 12. }))
                                .rounded(px(1.))
                                .bg(if is_active || is_hovered {
                                    lit_color
                                } else {
                                    rest_color
                                }),
                        )
                        .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                            if *hovering {
                                this.outline_hover = Some(bucket);
                            } else if this.outline_hover == Some(bucket) {
                                this.outline_hover = None;
                            }
                            cx.notify();
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.jump_to_entry(entry_index, cx)
                        }))
                        .when(is_hovered, |this| {
                            this.child(deferred(
                                anchored()
                                    .anchor(Anchor::LeftCenter)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(
                                        div().pl(px(26.)).child(
                                            popover_card(cx)
                                                .w(px(280.))
                                                .p(px(8.))
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .text_size(ui(12.))
                                                        .text_color(colors.text)
                                                        .child(preview_prompt),
                                                )
                                                .when_some(preview_reply, |this, reply| {
                                                    this.child(
                                                        div()
                                                            .text_size(ui(11.))
                                                            .text_color(colors.text_muted)
                                                            .child(reply),
                                                    )
                                                })
                                                .when(bucket_len > 1, |this| {
                                                    this.child(
                                                        div()
                                                            .text_size(ui(10.))
                                                            .text_color(colors.text_muted)
                                                            .child(t!(
                                                                "{count} prompts",
                                                                count = bucket_len
                                                            )),
                                                    )
                                                }),
                                        ),
                                    ),
                            ))
                        })
                }))
                .into_any_element(),
        )
    }

    fn jump_to_turn_of_entry(&mut self, entry_index: usize, cx: &mut Context<Self>) {
        let Some(turn_index) = self
            .turns
            .iter()
            .position(|turn| turn.user == Some(entry_index) || turn.items.contains(&entry_index))
        else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix: turn_index,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    pub(super) fn render_timeline(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let container = self.container_bounds.get()?;
        if f32::from(container.size.width) < TIMELINE_MIN_CONTAINER_WIDTH {
            return None;
        }
        let session = self.session.read(cx);
        let snapshots = session.metadata().snapshots.clone();
        let usages = session.metadata().turn_usages.clone();
        // A subagent view lists its own entries, but its checkpoints belong to
        // the main session, so only the main view offers restores.
        let checkpoints = if self.subagent.is_none() {
            session.metadata().checkpoints.clone()
        } else {
            Vec::new()
        };
        // A restore while the agent is running would fight the agent's own
        // edits, so the button only appears once the run has ended. A restore
        // held in another chat of this worktree hides it too, and so does a
        // turn that runs there; the view looked that worktree up when it was
        // made, so this is one flag read.
        let can_restore = !session.is_working()
            && !session.is_restoring()
            && !self.restore_state.in_progress()
            && !self.restore_state.running();
        let markers = timeline_markers(self.entries(cx), &snapshots, &usages, &checkpoints);
        if markers.len() < 2 {
            return None;
        }
        let buckets = tick_buckets(markers.len(), timeline_slots(f32::from(container.size.height)));
        let hovered = self.timeline_hover;
        let selected = self.timeline_selection;
        let colors = cx.theme().colors();
        let muted = ink(0.32, cx);
        let lit = colors.text;
        let accent_color = accent(cx);

        Some(
            v_flex()
                .absolute()
                .right(px(12.))
                .top_0()
                .bottom_0()
                .w(px(TIMELINE_RAIL_WIDTH))
                .items_end()
                .justify_center()
                .gap(px(TIMELINE_MARKER_GAP))
                .children(buckets.into_iter().enumerate().map(|(bucket, (start, end))| {
                    let representative = selected
                        .filter(|selected| *selected >= start && *selected < end)
                        .or_else(|| hovered.filter(|hover| *hover >= start && *hover < end))
                        .unwrap_or(start);
                    let marker = markers[representative].clone();
                    let entry_index = marker.entry_index;
                    // The representative may be a tool marker or a turn without a
                    // checkpoint, so look for the newest checkpointed turn in the
                    // whole bucket instead of only at the top of it.
                    let restore_turn = markers[start..end]
                        .iter()
                        .rev()
                        .find_map(|marker| match &marker.kind {
                            TimelineMarkerKind::Turn {
                                turn,
                                checkpoint: Some(_),
                                prompt,
                                ..
                            } => Some((*turn, prompt.clone())),
                            _ => None,
                        });
                    let tooltip: SharedString = match &marker.kind {
                        TimelineMarkerKind::Turn {
                            prompt,
                            usage: Some(usage),
                            ..
                        } => format!(
                            "{} · {}",
                            prompt,
                            t!(
                                "{input} in / {output} out",
                                input = usage.input_tokens,
                                output = usage.output_tokens
                            )
                        )
                        .into(),
                        TimelineMarkerKind::Turn { prompt, .. } => prompt.clone().into(),
                        TimelineMarkerKind::Tool { name } => name.clone().into(),
                        TimelineMarkerKind::Snapshot { snapshot } => {
                            if snapshot.is_tombstone() {
                                t!("Compacted here")
                            } else {
                                t!("Context snapshot")
                            }
                        }
                    };
                    let click_kind = marker.kind.clone();
                    let card_kind = marker.kind.clone();
                    let is_hovered = hovered == Some(bucket);
                    let is_selected = selected == Some(bucket);
                    let shape = match &marker.kind {
                        TimelineMarkerKind::Turn { .. } => div()
                            .h(px(10.))
                            .w(px(3.))
                            .rounded(px(1.))
                            .bg(if is_hovered || is_selected { lit } else { muted }),
                        TimelineMarkerKind::Tool { .. } => div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(if is_hovered || is_selected {
                                accent_color
                            } else {
                                muted
                            }),
                        TimelineMarkerKind::Snapshot { snapshot } if snapshot.is_tombstone() => {
                            div()
                                .size(px(7.))
                                .rounded(px(1.))
                                .border_1()
                                .border_color(muted)
                        }
                        TimelineMarkerKind::Snapshot { .. } => div()
                            .size(px(9.))
                            .rounded(px(1.))
                            .bg(if is_hovered || is_selected {
                                lit
                            } else {
                                accent_color
                            }),
                    };
                    div()
                        .id(("agent-timeline", bucket))
                        .relative()
                        .h(px(TIMELINE_MARKER_SLOT))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .cursor_pointer()
                        .tooltip(Tooltip::text(tooltip))
                        .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                            if *hovering {
                                this.timeline_hover = Some(bucket);
                            } else if this.timeline_hover == Some(bucket) {
                                this.timeline_hover = None;
                            }
                            cx.notify();
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match &click_kind {
                                TimelineMarkerKind::Snapshot { .. } => {
                                    this.timeline_selection =
                                        (this.timeline_selection != Some(bucket)).then_some(bucket);
                                }
                                _ => {
                                    if let Some(entry_index) = entry_index {
                                        this.jump_to_turn_of_entry(entry_index, cx);
                                    }
                                }
                            }
                            cx.notify();
                        }))
                        .child(shape)
                        .when(is_hovered && can_restore, |this| {
                            let Some((turn, prompt)) = restore_turn else {
                                return this;
                            };
                            let prompt: SharedString = prompt.into();
                            this.child(deferred(
                                anchored()
                                    .anchor(Anchor::RightCenter)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(
                                        div().pr(px(24.)).child(
                                            popover_card(cx)
                                                .w(px(280.))
                                                .p(px(8.))
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .text_size(ui(11.))
                                                        .text_color(colors.text_muted)
                                                        .child(prompt),
                                                )
                                                .child(
                                                    Button::new(
                                                        ("restore-turn", turn),
                                                        t!("Restore files"),
                                                    )
                                                    .style(ButtonStyle::OutlinedGhost)
                                                    .size(ButtonSize::Compact)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.restore_turn_checkpoint(
                                                                turn, window, cx,
                                                            );
                                                        },
                                                    )),
                                                ),
                                        ),
                                    ),
                            ))
                        })
                        .when(is_selected, |this| {
                            this.child(deferred(
                                anchored()
                                    .anchor(Anchor::RightCenter)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(
                                        div().pr(px(24.)).child(snapshot_card(&card_kind, cx)),
                                    ),
                            ))
                        })
                }))
                .into_any_element(),
        )
    }

    /// Puts the worktree back the way it was before `turn`.
    ///
    /// The confirmation says what is lost, because a restore also deletes the
    /// files the turn created.
    fn restore_turn_checkpoint(
        &mut self,
        turn: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.session.read(cx).metadata().cwd.clone();
        if self.session.read(cx).is_working()
            || self.session.read(cx).is_restoring()
            || crate::checkpoint::restore_in_progress(&cwd)
            || crate::checkpoint::run_in_progress(&cwd)
        {
            // The agent is still editing or another restore is running.
            return;
        }
        let Some(checkpoint) = self.session.read(cx).checkpoint_for_turn(turn) else {
            return;
        };
        if checkpoint.checkout.is_none() {
            self.session.update(cx, |session, cx| {
                session.push_notice(
                    t!("This checkpoint predates checkout verification and cannot be restored safely.").to_string(),
                    true,
                    cx,
                );
            });
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Restore the files to how they were before this turn?"),
            Some(&t!(
                "Files changed since then are replaced, and files created since then are deleted. This can't be undone."
            )),
            &[
                PromptButton::new(t!("Restore")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if !matches!(answer.await, Ok(0)) {
                return;
            }
            let restore = this
                .update(cx, |this, cx| {
                    if this.session.read(cx).is_working()
                        || crate::checkpoint::restore_in_progress(&cwd)
                        || crate::checkpoint::run_in_progress(&cwd)
                    {
                        // The agent started a turn, or a chat in this worktree
                        // started a restore, while the dialog was open.
                        return None;
                    }
                    Some(this.session.update(cx, |session, cx| {
                        session.restore_checkpoint(checkpoint, cx)
                    }))
                })
                .ok()
                .flatten();
            let Some(restore) = restore else {
                return;
            };
            let report = restore.await;
            this.update(cx, |this, cx| {
                let (message, is_error) = match &report {
                    Ok(report) if report.failed.is_empty() => (
                        t!(
                            "Restored {count} files to before this turn.",
                            count = report.restored + report.removed
                        )
                        .to_string(),
                        false,
                    ),
                    Ok(report) => (
                        t!(
                            "Restored {count} files. {failed} could not be restored; the recovery snapshot is listed in the log.",
                            count = report.restored + report.removed,
                            failed = report.failed.len()
                        )
                        .to_string(),
                        true,
                    ),
                    Err(error) => {
                        log::error!("could not restore a checkpoint: {error:#}");
                        (
                            t!("Could not restore the files. See the log for details.")
                                .to_string(),
                            true,
                        )
                    }
                };
                this.session
                    .update(cx, |session, cx| session.push_notice(message, is_error, cx));
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{ToolEntry, ToolStatus};

    #[test]
    fn timeline_markers_order_turns_tools_and_snapshots_by_time() {
        let entries = vec![
            Entry::User {
                text: "first".into(),
                at: 10,
                attachments: Vec::new(),
                skills: Vec::new(),
                undelivered: false,
            },
            Entry::Tool(ToolEntry {
                id: "tool-1".into(),
                call: ToolCall::Exec {
                    command: "ls".into(),
                },
                status: ToolStatus::Completed,
                output: None,
                diff: None,
            }),
            Entry::User {
                text: "second".into(),
                at: 30,
                attachments: Vec::new(),
                skills: Vec::new(),
                undelivered: false,
            },
        ];
        let snapshots = vec![ContextSnapshot {
            captured_at: 20,
            before_tokens: Some(100),
            manual: true,
            ..Default::default()
        }];
        let usages = vec![TurnUsage {
            turn: 0,
            input_tokens: 10,
            output_tokens: 5,
        }];
        let markers = timeline_markers(&entries, &snapshots, &usages, &[]);
        assert_eq!(markers.len(), 4);
        assert!(matches!(
            markers[0].kind,
            TimelineMarkerKind::Turn {
                usage: Some(_),
                ..
            }
        ));
        assert!(matches!(markers[1].kind, TimelineMarkerKind::Tool { .. }));
        assert!(matches!(markers[2].kind, TimelineMarkerKind::Snapshot { .. }));
        assert!(matches!(markers[3].kind, TimelineMarkerKind::Turn { .. }));
    }

    #[test]
    fn a_turn_marker_carries_its_checkpoint() {
        let entries = vec![Entry::User {
            text: "first".into(),
            at: 10,
            attachments: Vec::new(),
            skills: Vec::new(),
            undelivered: false,
        }];
        let checkpoints = vec![TurnCheckpoint {
            turn: 0,
            commit: "abc".into(),
            root: "/repo".into(),
            checkout: None,
            at: 5,
        }];
        let markers = timeline_markers(&entries, &[], &[], &checkpoints);

        let TimelineMarkerKind::Turn {
            turn,
            checkpoint: Some(checkpoint),
            ..
        } = &markers[0].kind
        else {
            panic!("the turn marker should carry its checkpoint");
        };
        assert_eq!(*turn, 0);
        assert_eq!(checkpoint.commit, "abc");
    }
}
