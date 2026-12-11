use super::composer_refs::DigestRef;
use super::messages::{clip_lines, ClippedLines};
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
