use crate::*;
use anyhow::{Context as _, Result};
use fs::Fs;
use paths::{cursor_keybindings_file_paths, vscode_keybindings_file_paths};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{path::Path, path::PathBuf, sync::Arc};

const KEYMAP_TAB_SIZE: usize = 2;

/// Why a `keybindings.json` could not be imported.
#[derive(Debug)]
pub enum VsCodeKeybindingsLoadError {
    /// The editor has no keybindings file at all.
    Missing { paths: Vec<PathBuf> },
    /// A keybindings file exists, but it could not be read or parsed.
    Broken(anyhow::Error),
}

impl VsCodeKeybindingsLoadError {
    /// True when the editor has no keybindings file. A file that exists but
    /// does not load is not missing.
    pub fn is_missing(&self) -> bool {
        matches!(self, VsCodeKeybindingsLoadError::Missing { .. })
    }
}

impl std::fmt::Display for VsCodeKeybindingsLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VsCodeKeybindingsLoadError::Missing { paths } => write!(
                f,
                "No keybindings file found, expected to find it in one of the following paths:\n{}",
                paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            VsCodeKeybindingsLoadError::Broken(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for VsCodeKeybindingsLoadError {}

/// A `keybindings.json` file written by VS Code or Cursor.
///
/// The file is an array of rules, each binding one key chord to one editor
/// command. Only the parts that have a Wu equivalent are imported; everything
/// else is reported in [`KeybindingImport::unmapped`] so the user learns what
/// did not come across instead of silently losing it.
pub struct VsCodeKeybindings {
    pub source: VsCodeSettingsSource,
    pub path: Arc<Path>,
    rules: Vec<VsCodeKeybindingRule>,
}

#[derive(Debug, Deserialize)]
struct VsCodeKeybindingRule {
    key: String,
    command: String,
    #[serde(default)]
    when: Option<String>,
}

impl VsCodeKeybindings {
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_str(content: &str, source: VsCodeSettingsSource) -> Result<Self> {
        Ok(Self {
            source,
            path: Path::new("/example-path/Code/User/keybindings.json").into(),
            rules: parse_rules(content)?,
        })
    }

    pub async fn load(
        source: VsCodeSettingsSource,
        fs: Arc<dyn Fs>,
    ) -> std::result::Result<Self, VsCodeKeybindingsLoadError> {
        let candidate_paths = match source {
            VsCodeSettingsSource::VsCode => vscode_keybindings_file_paths(),
            VsCodeSettingsSource::Cursor => cursor_keybindings_file_paths(),
        };
        let mut path = None;
        for candidate_path in candidate_paths.iter() {
            if fs.is_file(candidate_path).await {
                path = Some(candidate_path.clone());
            }
        }
        let Some(path) = path else {
            return Err(VsCodeKeybindingsLoadError::Missing {
                paths: candidate_paths,
            });
        };
        Self::load_path(path, source, fs).await
    }

    /// Loads one specific keybindings file, instead of the per-user locations
    /// `load` searches. Tests use it with a real file on disk.
    pub async fn load_path(
        path: PathBuf,
        source: VsCodeSettingsSource,
        fs: Arc<dyn Fs>,
    ) -> std::result::Result<Self, VsCodeKeybindingsLoadError> {
        let content = fs
            .load(&path)
            .await
            .with_context(|| {
                format!(
                    "Error loading the {} keybindings file from {}",
                    source,
                    path.display()
                )
            })
            .map_err(VsCodeKeybindingsLoadError::Broken)?;
        let rules = parse_rules(&content)
            .with_context(|| {
                format!(
                    "Error parsing the {} keybindings file from {}",
                    source,
                    path.display()
                )
            })
            .map_err(VsCodeKeybindingsLoadError::Broken)?;
        Ok(Self {
            source,
            path: path.into(),
            rules,
        })
    }

    /// Translates the rules into keymap sections, and collects the rules that
    /// have no Wu equivalent.
    pub fn translate(&self) -> KeybindingImport {
        let mut sections: Vec<Value> = Vec::new();
        let mut unmapped = Vec::new();
        // Rules for the same context are merged only while they are adjacent.
        // Merging every rule of a context into one section would move a rule
        // ahead of a later rule with another context, and so change which
        // binding wins when both contexts are active.
        let mut pending: Option<(String, Map<String, Value>)> = None;

        for rule in &self.rules {
            let Some(keystrokes) = translate_keystrokes(&rule.key) else {
                unmapped.push(UnmappedKeybinding {
                    key: rule.key.clone(),
                    command: rule.command.clone(),
                    reason: UnmappedKeybindingReason::InvalidKey,
                });
                continue;
            };
            let Some(action) = translate_command(&rule.command) else {
                unmapped.push(UnmappedKeybinding {
                    key: rule.key.clone(),
                    command: rule.command.clone(),
                    reason: UnmappedKeybindingReason::UnknownCommand,
                });
                continue;
            };
            let Some(context) = translate_context(rule.when.as_deref()) else {
                unmapped.push(UnmappedKeybinding {
                    key: rule.key.clone(),
                    command: rule.command.clone(),
                    reason: UnmappedKeybindingReason::UnsupportedContext,
                });
                continue;
            };

            let continues_section = matches!(&pending, Some((pending_context, _)) if *pending_context == context);
            if continues_section {
                if let Some((_, bindings)) = &mut pending {
                    bindings.insert(keystrokes, Value::String(action.to_owned()));
                }
            } else {
                if let Some((context, bindings)) = pending.take() {
                    sections.push(keymap_section(&context, bindings));
                }
                let mut bindings = Map::new();
                bindings.insert(keystrokes, Value::String(action.to_owned()));
                pending = Some((context, bindings));
            }
        }

        if let Some((context, bindings)) = pending {
            sections.push(keymap_section(&context, bindings));
        }

        KeybindingImport { sections, unmapped }
    }
}

fn keymap_section(context: &str, bindings: Map<String, Value>) -> Value {
    let mut section = Map::new();
    if !context.is_empty() {
        section.insert("context".to_string(), Value::String(context.to_owned()));
    }
    section.insert("bindings".to_string(), Value::Object(bindings));
    Value::Object(section)
}

fn parse_rules(content: &str) -> Result<Vec<VsCodeKeybindingRule>> {
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json_lenient::from_str(content).context("The keybindings file is not valid JSON")
}

/// The translated rules, ready to append to the user keymap.
#[derive(Debug, Default)]
pub struct KeybindingImport {
    /// One keymap section per run of adjacent rules with the same context, in
    /// source order, so a later rule still wins over an earlier one.
    pub sections: Vec<Value>,
    /// Rules that were left out, with the reason.
    pub unmapped: Vec<UnmappedKeybinding>,
}

impl KeybindingImport {
    pub fn binding_count(&self) -> usize {
        self.sections
            .iter()
            .filter_map(|section| section.get("bindings"))
            .filter_map(Value::as_object)
            .map(Map::len)
            .sum()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnmappedKeybinding {
    pub key: String,
    pub command: String,
    pub reason: UnmappedKeybindingReason,
}

impl std::fmt::Display for UnmappedKeybinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "\"{}\" ({}): {}",
            self.key,
            self.command,
            self.reason.description()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmappedKeybindingReason {
    InvalidKey,
    UnknownCommand,
    UnsupportedContext,
}

impl UnmappedKeybindingReason {
    pub fn description(&self) -> &'static str {
        match self {
            UnmappedKeybindingReason::InvalidKey => "the key could not be translated",
            UnmappedKeybindingReason::UnknownCommand => "no Wu action matches this command",
            UnmappedKeybindingReason::UnsupportedContext => {
                "the `when` clause could not be translated"
            }
        }
    }
}

/// Appends the translated sections to the user keymap file.
///
/// The keymap is edited as text so that comments and formatting in the
/// existing file survive, and the result is parsed before it is written: a
/// keymap that no longer loads would drop the bindings the user already had.
pub async fn import_vscode_keybindings(fs: Arc<dyn Fs>, import: &KeybindingImport) -> Result<()> {
    import_vscode_keybindings_at(fs, import, paths::keymap_file()).await
}

/// Same as [`import_vscode_keybindings`], for a specific keymap file path.
pub async fn import_vscode_keybindings_at(
    fs: Arc<dyn Fs>,
    import: &KeybindingImport,
    keymap_path: &Path,
) -> Result<()> {
    if import.sections.is_empty() {
        return Ok(());
    }

    let mut contents = KeymapFile::load_keymap_file_at(&fs, keymap_path).await?;
    // `append_top_level_array_value_in_json_text` replaces the whole text when
    // it finds no top-level array, which would drop every existing binding and
    // comment. Refuse to edit a keymap that does not load as a keymap.
    KeymapFile::parse(&contents)
        .context("The existing keymap is not a valid keymap; it was left unchanged")?;
    for section in &import.sections {
        let (range, text) = settings_json::append_top_level_array_value_in_json_text(
            &contents,
            section,
            KEYMAP_TAB_SIZE,
        );
        contents.replace_range(range, &text);
    }

    KeymapFile::parse(&contents).context("The imported keybindings do not form a valid keymap")?;

    fs.atomic_write(keymap_path.to_path_buf(), contents)
        .await
        .with_context(|| format!("Failed to write the keymap to {}", keymap_path.display()))
}

/// VS Code joins the modifiers of a chord with `+` and the chords of a
/// sequence with a space; Wu joins modifiers with `-`.
fn translate_keystrokes(key: &str) -> Option<String> {
    let mut chords = Vec::new();
    for chord in key.split_whitespace() {
        let mut parts: Vec<&str> = chord.split('+').collect();
        let key_name = parts.pop()?.trim();
        if key_name.is_empty() {
            return None;
        }
        // Physical key bindings, like `[KeyA]`, name a key by its position.
        // Wu does not translate them, and the token would never match a key
        // press, so they are reported instead of imported as a dead binding.
        if key_name.starts_with('[') && key_name.ends_with(']') {
            return None;
        }
        let key_name = key_name.to_ascii_lowercase();

        let mut keystroke = String::new();
        for modifier in parts {
            let modifier = match modifier.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => "ctrl",
                "shift" => "shift",
                "alt" => "alt",
                "cmd" | "meta" | "win" | "windows" | "super" => "cmd",
                _ => return None,
            };
            if !keystroke.is_empty() {
                keystroke.push('-');
            }
            keystroke.push_str(modifier);
        }
        if !keystroke.is_empty() {
            keystroke.push('-');
        }
        keystroke.push_str(&key_name);

        gpui::Keystroke::parse(&keystroke).ok()?;
        chords.push(keystroke);
    }

    if chords.is_empty() {
        None
    } else {
        Some(chords.join(" "))
    }
}

fn translate_command(command: &str) -> Option<&'static str> {
    Some(match command {
        "workbench.action.files.save" => "workspace::Save",
        "workbench.action.files.saveAll" => "workspace::SaveAll",
        "workbench.action.files.newUntitledFile" => "workspace::NewFile",
        "workbench.action.files.openFile" => "workspace::Open",
        "workbench.action.closeActiveEditor" => "pane::CloseActiveItem",
        "workbench.action.quickOpen" => "file_finder::Toggle",
        "workbench.action.showCommands" => "command_palette::Toggle",
        "workbench.action.navigateBack" => "pane::GoBack",
        "workbench.action.navigateForward" => "pane::GoForward",
        "workbench.action.splitEditor" => "pane::SplitRight",
        "workbench.action.toggleSidebarVisibility" => "workspace::ToggleLeftDock",
        "workbench.action.togglePanel" => "workspace::ToggleBottomDock",
        "workbench.action.terminal.toggleTerminal" => "terminal_panel::Toggle",
        "workbench.action.terminal.new" => "workspace::NewTerminal",
        "undo" => "editor::Undo",
        "redo" => "editor::Redo",
        "editor.action.clipboardCutAction" => "editor::Cut",
        "editor.action.clipboardCopyAction" => "editor::Copy",
        "editor.action.clipboardPasteAction" => "editor::Paste",
        "editor.action.selectAll" => "editor::SelectAll",
        "editor.action.commentLine" => "editor::ToggleComments",
        "editor.action.blockComment" => "editor::ToggleBlockComments",
        "editor.action.formatDocument" => "editor::Format",
        "editor.action.formatSelection" => "editor::FormatSelections",
        "editor.action.indentLines" => "editor::Indent",
        "editor.action.outdentLines" => "editor::Outdent",
        "editor.action.moveLinesUpAction" => "editor::MoveLineUp",
        "editor.action.moveLinesDownAction" => "editor::MoveLineDown",
        "editor.action.copyLinesUpAction" => "editor::DuplicateLineUp",
        "editor.action.copyLinesDownAction" => "editor::DuplicateLineDown",
        "editor.action.insertCursorAbove" => "editor::AddSelectionAbove",
        "editor.action.insertCursorBelow" => "editor::AddSelectionBelow",
        "editor.action.deleteLines" => "editor::DeleteLine",
        "editor.action.joinLines" => "editor::JoinLines",
        "editor.action.transformToUppercase" => "editor::ConvertToUpperCase",
        "editor.action.transformToLowercase" => "editor::ConvertToLowerCase",
        "editor.action.sortLinesAscending" => "editor::SortLinesCaseSensitive",
        "editor.action.toggleWordWrap" => "editor::ToggleSoftWrap",
        "editor.action.organizeImports" => "editor::OrganizeImports",
        "actions.find" => "buffer_search::Deploy",
        "editor.action.startFindReplaceAction" => "buffer_search::DeployReplace",
        "editor.action.gotoLine" => "go_to_line::Toggle",
        "editor.action.revealDefinition" => "editor::GoToDefinition",
        "editor.action.revealDefinitionAside" => "editor::GoToDefinitionSplit",
        "editor.action.referenceSearch.trigger" => "editor::FindAllReferences",
        "editor.action.rename" => "editor::Rename",
        "editor.action.quickFix" => "editor::ToggleCodeActions",
        "editor.action.triggerSuggest" => "editor::ShowCompletions",
        "editor.action.triggerParameterHints" => "editor::ShowSignatureHelp",
        "editor.fold" => "editor::Fold",
        "editor.unfold" => "editor::UnfoldLines",
        _ => return None,
    })
}

/// Maps the VS Code `when` clause to a Wu keymap context.
///
/// Only the clauses that have an exact counterpart are translated. A guessed
/// context would make the binding fire somewhere the user did not ask for, so
/// an unknown clause is reported instead of dropped or widened.
fn translate_context(when: Option<&str>) -> Option<String> {
    let Some(when) = when.map(str::trim).filter(|when| !when.is_empty()) else {
        return Some(String::new());
    };

    // Wu has no read-only editor predicate. The command is a no-op in a
    // read-only buffer anyway, so the clause is dropped from the context.
    let when = when.replace("&& !editorReadonly", "");
    let when = when.trim();

    Some(match when {
        // Wu's bare `Editor` also matches single-line and auto-height inputs
        // (the search panel and buffer search). VS Code's `editorTextFocus`
        // excludes those, so keep this to full editors.
        "editorTextFocus" => "Editor && mode == full".to_string(),
        "textInputFocus" => "Editor || Terminal".to_string(),
        "terminalFocus" => "Terminal".to_string(),
        "filesExplorerFocus" | "explorerViewletFocus" => "ProjectPanel".to_string(),
        "searchViewletFocus" => "SearchPanel".to_string(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translate(content: &str) -> KeybindingImport {
        VsCodeKeybindings::from_str(content, VsCodeSettingsSource::VsCode)
            .expect("the keybindings should parse")
            .translate()
    }

    #[test]
    fn translates_keystrokes() {
        assert_eq!(
            translate_keystrokes("ctrl+shift+p"),
            Some("ctrl-shift-p".to_string())
        );
        assert_eq!(
            translate_keystrokes("ctrl+k ctrl+s"),
            Some("ctrl-k ctrl-s".to_string())
        );
        assert_eq!(
            translate_keystrokes("shift+alt+f"),
            Some("shift-alt-f".to_string())
        );
        assert_eq!(
            translate_keystrokes("cmd+shift+["),
            Some("cmd-shift-[".to_string())
        );
        assert_eq!(translate_keystrokes("ctrl+-"), Some("ctrl--".to_string()));
        assert_eq!(translate_keystrokes("ctrl+"), None);
        assert_eq!(translate_keystrokes("hyper+x"), None);
        assert_eq!(translate_keystrokes("ctrl+[KeyA]"), None);
        assert_eq!(translate_keystrokes("[KeyA]"), None);
    }

    #[test]
    fn physical_key_tokens_are_reported_and_not_imported() {
        let import = translate(r#"[{ "key": "ctrl+[KeyA]", "command": "undo" }]"#);

        assert_eq!(import.binding_count(), 0);
        assert!(import.sections.is_empty());
        assert_eq!(
            import.unmapped[0].reason,
            UnmappedKeybindingReason::InvalidKey
        );
    }

    #[test]
    fn rules_keep_their_source_order_across_contexts() {
        let import = translate(
            r#"[
              { "key": "ctrl+s", "command": "workbench.action.files.saveAll" },
              { "key": "ctrl+s", "command": "workbench.action.files.save", "when": "editorTextFocus" },
              { "key": "ctrl+s", "command": "workbench.action.files.saveAll" }
            ]"#,
        );

        let contexts: Vec<&str> = import
            .sections
            .iter()
            .map(|section| section.get("context").and_then(Value::as_str).unwrap_or(""))
            .collect();
        assert_eq!(contexts, ["", "Editor && mode == full", ""]);
        // The last rule in the file wins, as it does in VS Code.
        assert_eq!(
            import.sections[2]["bindings"]["ctrl-s"],
            Value::String("workspace::SaveAll".to_string())
        );
    }

    #[gpui::test]
    async fn an_invalid_keymap_is_left_untouched(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let fs = fs::FakeFs::new(cx.background_executor.clone());
        let keymap_path = PathBuf::from("/root/.config/wu/keymap.json");
        let original = "{ \"bindings\": { \"ctrl-s\": \"workspace::Save\" } }\n";
        fs.insert_tree(
            Path::new("/root"),
            serde_json::json!({
                ".config": {
                    "wu": {
                        "keymap.json": original
                    }
                }
            }),
        )
        .await;

        let import = translate(
            r#"[{ "key": "ctrl+shift+p", "command": "workbench.action.showCommands" }]"#,
        );
        let result = import_vscode_keybindings_at(fs.clone(), &import, &keymap_path).await;

        assert!(
            result.is_err(),
            "importing into a keymap that is not an array must fail"
        );
        assert_eq!(
            fs.load(&keymap_path).await.expect("the keymap should load"),
            original,
            "the existing keymap must not be replaced"
        );
    }

    #[test]
    fn maps_commands() {
        assert_eq!(
            translate_command("workbench.action.files.save"),
            Some("workspace::Save")
        );
        assert_eq!(
            translate_command("workbench.action.terminal.toggleTerminal"),
            Some("terminal_panel::Toggle")
        );
        assert_eq!(translate_command("extension.doesSomething"), None);
    }

    #[test]
    fn maps_when_clauses() {
        assert_eq!(translate_context(None), Some(String::new()));
        assert_eq!(translate_context(Some("  ")), Some(String::new()));
        assert_eq!(
            translate_context(Some("editorTextFocus")),
            Some("Editor && mode == full".to_string())
        );
        assert_eq!(
            translate_context(Some("editorTextFocus && !editorReadonly")),
            Some("Editor && mode == full".to_string())
        );
        assert_eq!(
            translate_context(Some("terminalFocus")),
            Some("Terminal".to_string())
        );
        assert_eq!(translate_context(Some("inDebugRepl")), None);
    }

    #[test]
    fn builds_sections_and_reports_what_was_left_out() {
        let import = translate(
            r#"
            // Cursor keybindings
            [
              { "key": "ctrl+shift+p", "command": "workbench.action.showCommands" },
              { "key": "ctrl+k ctrl+s", "command": "workbench.action.files.save", "when": "editorTextFocus" },
              { "key": "ctrl+alt+x", "command": "extension.doesSomething" },
              { "key": "ctrl+shift+y", "command": "editor.action.formatDocument", "when": "inDebugRepl" },
            ]
        "#,
        );

        assert_eq!(import.binding_count(), 2);
        assert_eq!(
            import.sections,
            vec![
                serde_json::json!({ "bindings": { "ctrl-shift-p": "command_palette::Toggle" } }),
                serde_json::json!({
                    "context": "Editor && mode == full",
                    "bindings": { "ctrl-k ctrl-s": "workspace::Save" },
                }),
            ]
        );

        let reasons: Vec<_> = import.unmapped.iter().map(|rule| rule.reason).collect();
        assert_eq!(
            reasons,
            vec![
                UnmappedKeybindingReason::UnknownCommand,
                UnmappedKeybindingReason::UnsupportedContext,
            ]
        );
        assert_eq!(import.unmapped[0].key, "ctrl+alt+x");
        assert!(
            import.unmapped[0]
                .to_string()
                .contains("extension.doesSomething")
        );
    }

    #[test]
    fn appending_keeps_the_existing_keymap_and_its_comments() {
        let import =
            translate(r#"[{ "key": "ctrl+shift+p", "command": "workbench.action.showCommands" }]"#);
        assert_eq!(import.sections.len(), 1);

        let mut contents = "[\n  // keep me\n]\n".to_string();
        for _ in 0..2 {
            for section in &import.sections {
                let (range, text) = settings_json::append_top_level_array_value_in_json_text(
                    &contents,
                    section,
                    KEYMAP_TAB_SIZE,
                );
                contents.replace_range(range, &text);
            }
        }

        assert!(contents.contains("// keep me"));
        let keymap = KeymapFile::parse(&contents).expect("the appended keymap should parse");
        assert_eq!(keymap.sections().count(), 2);
    }

    #[gpui::test]
    async fn imports_a_real_keybindings_file_into_the_keymap(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let dir = tempfile::tempdir().expect("a temp dir should be available");
        let keybindings_path = dir.path().join("keybindings.json");
        // A real `keybindings.json` has comments and a mix of bindings that do
        // and do not exist in Wu.
        std::fs::write(
            &keybindings_path,
            r#"// Place your key bindings here
[
  { "key": "ctrl+shift+s", "command": "workbench.action.files.saveAll" },
  { "key": "ctrl+k ctrl+t", "command": "workbench.action.showCommands", "when": "editorTextFocus" },
  { "key": "alt+up", "command": "editor.action.moveLinesUpAction", "when": "editorTextFocus" },
  { "key": "ctrl+alt+p", "command": "extension.example.doThing" }
]
"#,
        )
        .expect("the keybindings file should be written");

        let keymap_path = dir.path().join("keymap.json");
        std::fs::write(&keymap_path, "[\n  // my own bindings\n]\n")
            .expect("the keymap should be written");

        let fs: Arc<dyn Fs> = Arc::new(fs::RealFs::new(None, cx.executor()));
        let keybindings =
            VsCodeKeybindings::load_path(keybindings_path, VsCodeSettingsSource::VsCode, fs.clone())
                .await
                .expect("the keybindings file should load from disk");
        let import = keybindings.translate();
        assert_eq!(import.binding_count(), 3);
        assert_eq!(import.unmapped.len(), 1);

        import_vscode_keybindings_at(fs, &import, &keymap_path)
            .await
            .expect("the keymap should be written");

        let contents =
            std::fs::read_to_string(&keymap_path).expect("the keymap should be on disk");
        assert!(
            contents.contains("// my own bindings"),
            "the existing keymap should be kept: {contents}"
        );
        let keymap = KeymapFile::parse(&contents).expect("the written keymap should load");
        assert_eq!(keymap.sections().count(), 2);
        let keystrokes: Vec<&str> = keymap
            .sections()
            .flat_map(|section| section.bindings())
            .map(|(keystrokes, _)| keystrokes.as_str())
            .collect();
        assert_eq!(keystrokes, ["ctrl-shift-s", "ctrl-k ctrl-t", "alt-up"]);
    }

    #[test]
    fn a_file_with_only_comments_is_empty() {
        let import = translate("[\n  // nothing yet\n]\n");
        assert_eq!(import.binding_count(), 0);
        assert!(import.sections.is_empty());
        assert!(import.unmapped.is_empty());
    }
}
