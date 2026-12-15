use super::*;

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedCompareColumn {
    pub(super) id: String,
    pub(super) kind: AgentKind,
    #[serde(default)]
    pub(super) entries: Vec<SerializedEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) turn_usages: Vec<TurnUsage>,
    #[serde(default)]
    pub(super) status: Option<DoneStatus>,
}

/// One agent's result column in a fanned-out run. The prompt and its context
/// belong to the parent session; a column owns only the agent's own events.
pub struct CompareColumn {
    pub(super) id: String,
    pub(super) kind: AgentKind,
    pub(super) label: SharedString,
    pub(super) model: Option<SharedString>,
    pub(super) harness: Arc<dyn Harness>,
    pub(super) transcript: Transcript,
    pub(super) turn_usages: Vec<TurnUsage>,
    pub(super) working: bool,
    pub(super) status: Option<DoneStatus>,
    pub(super) native_session_id: Option<String>,
    pub(super) context_tokens: Option<u64>,
    pub(super) run: Option<ActiveRun>,
}

impl CompareColumn {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> AgentKind {
        self.kind
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }

    pub fn model(&self) -> Option<&SharedString> {
        self.model.as_ref()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn turn_usages(&self) -> &[TurnUsage] {
        &self.turn_usages
    }

    pub fn working(&self) -> bool {
        self.working
    }

    pub fn status(&self) -> Option<DoneStatus> {
        self.status
    }

    pub fn context_tokens(&self) -> Option<u64> {
        self.context_tokens
    }
}

impl AgentSession {
    pub fn columns(&self) -> &[CompareColumn] {
        &self.columns
    }

    pub fn column(&self, id: &str) -> Option<&CompareColumn> {
        self.columns.iter().find(|column| column.id == id)
    }


    pub fn stop_columns(&mut self, cx: &mut Context<Self>) {
        if self.columns.is_empty() {
            return;
        }
        for column in &mut self.columns {
            if let Some(run) = column.run.take() {
                run.interrupt.cancel();
            }
            if column.working || column.status.is_none() {
                column.status = Some(DoneStatus::Interrupted);
            }
            column.working = false;
            column.transcript.cancel_running_tools();
        }
        self.save_entries(cx);
        cx.notify();
    }

    /// Runs one shared prompt in several agents, each in its own result column.
    pub fn fan_out(&mut self, prompt: Prompt, kinds: Vec<AgentKind>, cx: &mut Context<Self>) {
        let harnesses = kinds.iter().copied().map(AgentKind::new_harness).collect();
        self.fan_out_with_harnesses(prompt, kinds, harnesses, cx);
    }

    pub(super) fn fan_out_with_harnesses(
        &mut self,
        prompt: Prompt,
        kinds: Vec<AgentKind>,
        harnesses: Vec<Arc<dyn Harness>>,
        cx: &mut Context<Self>,
    ) {
        let settings = self.metadata.settings.clone();
        let cwd = self.metadata.cwd.to_string_lossy().into_owned();
        let deepseek_api_key = crate::deepseek_api_key(cx);
        let auto_compact_tokens = self.auto_compact_tokens(cx);
        let chrome = AgentChatSettings::get_global(cx).claude_in_chrome;
        for (kind, harness) in kinds.into_iter().zip(harnesses) {
            let id = uuid::Uuid::new_v4().to_string();
            let mut column = CompareColumn {
                id: id.clone(),
                kind,
                label: kind.label().into(),
                model: None,
                harness,
                transcript: Transcript::default(),
                turn_usages: Vec::new(),
                working: true,
                status: None,
                native_session_id: None,
                context_tokens: None,
                run: None,
            };
            column.transcript.push_user(
                prompt.text.clone(),
                prompt.attachments.clone(),
                prompt.skills.clone(),
            );
            let request = RunRequest {
                prompt: prompt.text.clone(),
                attachments: attachment_paths(&prompt.attachments),
                skills: prompt.skills.clone(),
                model: None,
                reasoning: None,
                model_options: serde_json::Map::new(),
                cwd: cwd.clone(),
                permission: settings.permission,
                resume: None,
                fork: None,
                deepseek_api_key: deepseek_api_key.clone(),
                mcp_servers: Vec::new(),
                auto_compact_tokens,
                chrome,
                drop_prompt: None,
                ephemeral: false,
            };
            let (steering_tx, steering_rx) = tokio::sync::mpsc::channel(32);
            let interrupt = CancellationToken::new();
            let (permission_tx, permission_rx) = tokio::sync::watch::channel(settings.permission);
            let controls = RunControls {
                // A column has no question UI of its own; answer with no choices
                // rather than leaving the harness waiting for the shared composer.
                request_input: Box::new(|_questions| {
                    let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                    if answer_tx.send(Vec::new()).is_err() {
                        log::debug!("agent stopped waiting for an answer");
                    }
                    answer_rx
                }),
                steering: steering_rx,
                interrupt: interrupt.clone(),
                permission: permission_rx,
            };
            let harness = column.harness.clone();
            let worktree = self.metadata.cwd.clone();
            let lease_root = worktree.clone();
            let work = spawn_agent_work(cx, async move {
                // A column edits the same worktree as every other run, so it
                // takes the worktree lease before it starts.
                let lease = crate::checkpoint::RunLease::acquire(&lease_root).await;
                harness
                    .run(request, controls)
                    .await
                    .map(|stream| (lease, stream))
            });
            let events = cx.spawn(async move |this, cx| {
                let (lease, mut stream) = match work.await {
                    Ok(Ok(run)) => run,
                    Ok(Err(error)) => {
                        this.update(cx, |this, cx| {
                            this.fail_column(&id, error.to_string(), cx)
                        })
                        .log_err();
                        return;
                    }
                    Err(error) => {
                        this.update(cx, |this, cx| {
                            this.fail_column(&id, error.to_string(), cx)
                        })
                        .log_err();
                        return;
                    }
                };
                let stored = this
                    .update(cx, |this, _| {
                        if let Some(column) = this.columns.iter_mut().find(|column| column.id == id)
                            && let Some(run) = &mut column.run
                        {
                            run.lease = Some(lease);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !stored {
                    return;
                }
                while let Some(event) = stream.next().await {
                    let update = match event {
                        Ok(event) => {
                            // A column that stays open after its turn can work
                            // again on a later event, so it takes the lease
                            // again before that event lands.
                            let needs_lease = this
                                .update(cx, |this, _| {
                                    this.columns
                                        .iter()
                                        .find(|column| column.id == id)
                                        .and_then(|column| column.run.as_ref())
                                        .is_some_and(|run| run.lease.is_none())
                                })
                                .unwrap_or(false);
                            if needs_lease {
                                let lease =
                                    crate::checkpoint::RunLease::acquire(&worktree).await;
                                let kept = this
                                    .update(cx, |this, _| {
                                        if let Some(column) =
                                            this.columns.iter_mut().find(|column| column.id == id)
                                            && let Some(run) = &mut column.run
                                        {
                                            run.lease = Some(lease);
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if !kept {
                                    return;
                                }
                            }
                            let applied = this.update(cx, |this, cx| {
                                this.apply_column_event(&id, event, cx);
                                this.columns
                                    .iter()
                                    .find(|column| column.id == id)
                                    .is_some_and(|column| column.working)
                            });
                            match applied {
                                Ok(working) => {
                                    // A turn that ended lets go of the lease; the
                                    // column can stay open and idle.
                                    if !working {
                                        this.update(cx, |this, _| {
                                            if let Some(column) = this
                                                .columns
                                                .iter_mut()
                                                .find(|column| column.id == id)
                                                && let Some(run) = &mut column.run
                                            {
                                                run.lease = None;
                                            }
                                        })
                                        .log_err();
                                    }
                                    Ok(())
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Err(error) => this.update(cx, |this, cx| {
                            this.column_notice(&id, error.to_string(), cx)
                        }),
                    };
                    if update.is_err() {
                        return;
                    }
                }
                this.update(cx, |this, cx| this.column_stream_ended(&id, cx))
                    .log_err();
            });
            column.run = Some(ActiveRun {
                steering: steering_tx,
                interrupt,
                permission: permission_tx,
                lease: None,
                _events: events,
            });
            self.columns.push(column);
        }
        self.save_entries(cx);
        cx.notify();
    }

    pub(super) fn apply_column_event(&mut self, column_id: &str, event: AgentEvent, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        {
            let Some(column) = self.columns.iter_mut().find(|column| column.id == column_id)
            else {
                return;
            };
            match event {
                AgentEvent::SessionStarted {
                    session_id, model, ..
                } => {
                    if !session_id.is_empty() {
                        column.native_session_id = Some(session_id);
                    }
                    if !model.is_empty() {
                        column.model = Some(model.into());
                    }
                }
                AgentEvent::TextDelta { text } => {
                    column
                        .transcript
                        .append_text(&text, false, &languages, cx);
                }
                AgentEvent::ReasoningDelta { text } => {
                    column
                        .transcript
                        .append_text(&text, true, &languages, cx);
                }
                AgentEvent::AssistantMessageCompleted { .. } => {
                    column.transcript.text_block_open = false;
                }
                AgentEvent::ToolCall { id, call } => {
                    column.transcript.start_tool(id, call);
                }
                AgentEvent::ToolResult {
                    id,
                    is_error,
                    output,
                    diff,
                } => {
                    column
                        .transcript
                        .finish_tool(&id, is_error, output, diff);
                }
                AgentEvent::ContextUsage { tokens, .. } => {
                    column.context_tokens = tokens;
                }
                AgentEvent::Usage {
                    input_tokens,
                    output_tokens,
                } => {
                    if let Some(usage) = column.turn_usages.last_mut() {
                        usage.input_tokens = usage.input_tokens.saturating_add(input_tokens);
                        usage.output_tokens = usage.output_tokens.saturating_add(output_tokens);
                    } else {
                        column.turn_usages.push(TurnUsage {
                            turn: 0,
                            input_tokens,
                            output_tokens,
                        });
                    }
                }
                AgentEvent::Error { message } => {
                    column.transcript.push_notice(message, true);
                }
                AgentEvent::Done {
                    status,
                    session_id,
                    ..
                } => {
                    if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
                        column.native_session_id = Some(session_id);
                    }
                    column.working = false;
                    column.status = Some(status);
                    column.transcript.text_block_open = false;
                    column.transcript.cancel_running_tools();
                }
                _ => {}
            }
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn column_notice(&mut self, column_id: &str, message: String, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            column.transcript.push_notice(message, true);
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn fail_column(&mut self, column_id: &str, message: String, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            column.transcript.push_notice(message, true);
            column.working = false;
            column.status = Some(DoneStatus::Errored);
            column.run = None;
        }
        self.save_entries(cx);
        cx.notify();
    }

    fn column_stream_ended(&mut self, column_id: &str, cx: &mut Context<Self>) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.id == column_id)
        {
            if column.working && column.status.is_none() {
                column.status = Some(DoneStatus::Interrupted);
            }
            column.working = false;
            column.transcript.cancel_running_tools();
        }
        self.save_entries(cx);
        cx.notify();
    }
}
