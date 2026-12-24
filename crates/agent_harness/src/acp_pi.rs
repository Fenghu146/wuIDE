use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::read_json;

// The isolated Pi home inherits the user's global `settings.json`, whose
// `defaultProvider` (a cc-switch alias) does not exist inside the isolated
// model store. Without a valid provider Pi falls back to a model with no
// credentials and answers every prompt with an empty message. Seed a provider
// that actually resolves — the local model gateway this build talks to — and
// point the default at it unless the configured provider is one we can reach.
// The gateway is one specific local setup, not something every install has,
// so it is only seeded when something is actually listening there; otherwise
// the user's config is left untouched instead of being silently rewritten to
// point at a dead endpoint.
pub(super) const LOCAL_PROVIDER_ID: &str = "magpie";
const LOCAL_PROVIDER_BASE_URL: &str = "http://127.0.0.1:3425/v1";
const LOCAL_PROVIDER_ADDR: &str = "127.0.0.1:3425";
const LOCAL_PROVIDER_API_KEY: &str = "magpie";
pub(super) const PI_DEFAULT_MODEL: &str = "auto/deepseek-v4.1-flash";

// Bump when the addendum text changes, so a file written by an older build is
// recognizable. Pi reads it from the agent directory on every start.
pub(super) const PI_ADDENDUM_VERSION: u32 = 7;

const GIT_IDENTITY_VARIABLES: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

// Decision table for the sandboxed Pi HOME (issue #32); FORK.md keeps the same
// table. Update both when a path or its verdict changes.
//
// | path / variable | verdict | why |
// | --- | --- | --- |
// | `HOME` | private | Pi children get `<data-dir>/agents/pi-home`; the subpaths below carry their own verdicts. |
// | `USERPROFILE` | private | Set to the same `pi-home` on every platform, so Windows tools that resolve from it land in the sandbox. |
// | `PI_CODING_AGENT_DIR` | private | Set to `pi-home/.pi/agent`, so Pi's config, credentials and sessions stay inside the sandbox. |
// | `pi-home/.gitconfig` | mirror on start, merge on write | Seeded from the real `~/.gitconfig` by `mirror_git_config`; `MirrorRecord.adopted` keeps an edit made inside the sandbox. |
// | `pi-home/.pi/agent/{auth.json,models.json,models-store.json,settings.json}` | mirror on start, merge on write | Seeded from the global `~/.pi/agent` by `mirror_pi_config`; the same ledger protects sandbox edits and `resync_pi_from_global` re-seeds on request. |
// | `GIT_CONFIG_GLOBAL` | pass through | Never set by WuIDE; an explicit value is inherited (identity variables are forwarded by `git_identity_env`), otherwise Git uses the mirrored `pi-home/.gitconfig`. |
// | `XDG_CONFIG_HOME` | pass through | Not redirected, so tools that use it still read and write the real user config directory. |
// | `LOCALAPPDATA` / `APPDATA` | pass through | Not redirected; only the `USERPROFILE`-derived WinGet root below moves into the sandbox. |
// | WinGet portable root (`%USERPROFILE%\AppData\Local\Microsoft\WinGet`) | private but visible | Isolated with `pi-home`; `APPEND_SYSTEM.md` tells Pi to pass `--location` outside it or report where a tool landed. The data settings preserve it but do not list a path. |
// | build-cache roots (`.cargo/{git,registry,target}`, `.rustup/{downloads,toolchains}`, `.npm`, `.cache`, `go/pkg/mod`) | private but visible | Rebuildable and isolated; Settings → Agent Chat → Agent Data (added in #23) shows their size and clears only the `CACHE_DIRECTORIES` allowlist in `sandbox_cache.rs`. |
//
// "private but visible" means the user can find and clean the path from inside
// the IDE: the #23 data section measures and clears caches, and states that Pi
// data, `.gitconfig` and WinGet installs are preserved.

/// Build an isolated `$HOME` for the bundled Pi agent and seed it with the
/// user's existing model/credential files (but not their globally installed
/// extensions, which would need `npm` at runtime).
///
/// The first launch imports the global Pi config. Later launches keep the
/// sandbox copy once it was edited there, so a model chosen in WuIDE is not
/// replaced by the global default on the next turn.
pub(super) fn prepare_pi_home(program: &Path, agent_root: &Path) -> Option<(PathBuf, PathBuf)> {
    // The per-user directory that holds each agent's isolated plugins,
    // credentials and session state. `paths` owns the location, including the
    // `--user-data-dir` override, so the agents look where the editor writes.
    let base = paths::agents_data_dir();
    let home = base.join("pi-home");
    let agent_dir = home.join(".pi").join("agent");
    let acp_dir = home.join(".pi").join("pi-acp");
    if let Err(error) = std::fs::create_dir_all(&agent_dir)
        .and_then(|_| std::fs::create_dir_all(&acp_dir))
    {
        log::warn!("failed to prepare Pi home {home:?}: {error}");
        return None;
    }
    // This directory holds the user's API credentials and full transcripts of
    // every conversation, so keep it owner-only. The default umask leaves it at
    // 0755, which is world-readable.
    for dir in [&home, &home.join(".pi"), &agent_dir, &acp_dir] {
        if let Err(error) = restrict_to_owner(dir) {
            log::warn!("failed to restrict permissions on {dir:?}: {error}");
        }
    }
    write_pi_addendum(&agent_dir);
    write_pi_mcp_config(&agent_dir, agent_root, program);

    let settings_path = agent_dir.join("settings.json");
    if let Some(source_agent) = source_pi_agent_dir() {
        mirror_pi_config(&source_agent, &agent_dir);
    } else if !settings_path.exists() {
        write_empty_pi_settings(&settings_path);
    }

    // Git looks up its identity under $HOME, which is isolated for Pi. Mirror
    // the user's config so `git commit` keeps the right author there.
    mirror_git_config(&home);

    if let Err(error) = ensure_local_pi_provider(&agent_dir, &settings_path) {
        log::warn!("failed to configure the Pi model provider: {error}");
    }

    // Every write above created the file with the ambient umask.
    for name in [
        "settings.json",
        "auth.json",
        "models.json",
        "models-store.json",
    ] {
        let path = agent_dir.join(name);
        if path.is_file()
            && let Err(error) = restrict_to_owner(&path)
        {
            log::warn!("failed to restrict permissions on {path:?}: {error}");
        }
    }

    Some((home, agent_dir))
}

/// Where Pi looks for the instructions Wu appends to its system prompt.
pub(super) fn pi_addendum_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("APPEND_SYSTEM.md")
}

/// The instructions Wu appends to Pi's system prompt.
///
/// Pi reads `APPEND_SYSTEM.md` from its agent directory on every start and adds
/// it to its own prompt as an `<addendum>` block. The agent directory is shared
/// by every chat and every project, so this text stays free of project and
/// session state: Pi derives whatever it needs from its working directory.
pub(super) fn pi_addendum(version: u32) -> String {
    format!(
        r#"<!-- wu:pi-addendum:v{version} -->
# Working inside Wu

You are running inside Wu (wuIDE), a fork of the Zed editor built on GPUI. Wu
has a built-in Pi agent and adds these instructions to your system prompt every
time it starts you.

- Your working directory is the project root. Treat it as the base for every
  relative path.
- Project conventions live in `AGENTS.md` at the project root. Read it before
  making structural or stylistic decisions about this codebase.
- Wu serves the project's structure as two tools: `repo_map` lists the files the
  rest of the repository refers to most, with their definitions, and `symbols`
  lists one file's definitions. Call `repo_map` when structural context would
  help - which files matter, where something lives - instead of guessing from
  directory listings or search results. If it reports that no snapshot exists
  yet, ask the user to open the Repository Map panel and try again; never invent
  the map.
- Wu also records the language-server diagnostics of the project and serves them
  as `diagnostics`. When you need to know about compile errors or warnings, call
  `diagnostics` first instead of guessing from the source or asking the user to
  paste errors. If it reports that the snapshot is stale, call it again in a
  moment: Wu refreshes the snapshot on the first call. If no snapshot exists
  yet, ask the user to open the Problems panel so the IDE can write one, then
  call it again.
- To locate text, call `search`. It scans the working tree, including files that
  are not tracked by git, and returns project-relative paths with line numbers.
  It is a case-sensitive literal substring search, not a regex engine; narrow
  it with `path` in a large repository or raise `limit` when results are cut
  short. Prefer `repo_map` when you need structural context.
- This file is shared by every project and every chat, so it holds no project or
  session state. Derive anything project-specific from the working directory.
- Your `HOME` is a private sandbox (`pi-home`), not the user's real home. Tool
  installers that resolve paths from `HOME` write into that sandbox: `go install`
  defaults to `GOPATH=$HOME/go` with binaries in `$HOME/go/bin`, and other
  toolchains behave the same way. If you install a tool for the user to keep
  using, set the destination explicitly (for example `GOBIN`) or tell them where
  it landed, or they will not find it on their normal PATH. The IDE's gopls uses
  the system environment and its own `GOBIN`, so it is unaffected.
- On Windows, `USERPROFILE` is also redirected to the same sandbox. `winget
  install` resolves portable packages under `%USERPROFILE%/AppData/Local/Microsoft/WinGet`,
  so they land under `pi-home/AppData/Local/Microsoft/WinGet` and are NOT on the
  user's normal PATH; a real terminal
  will not find those binaries. For a portable tool the user wants to keep, pass
  an explicit `--location` outside the sandbox, or tell them where it landed and
  that they must add it to PATH themselves. Do not claim a winget install is
  globally available just because it reported success.
- Reply in the language the user writes in.
"#
    )
}

/// Writes Wu's addendum into the isolated Pi agent directory.
///
/// This runs before every Pi launch and overwrites the file, so a launch never
/// depends on leftovers. It never touches the user's own `AGENTS.md`, and a
/// failure only costs the addendum - Pi still starts.
pub(super) fn write_pi_addendum(agent_dir: &Path) {
    let path = pi_addendum_path(agent_dir);
    if let Err(error) = std::fs::write(&path, pi_addendum(PI_ADDENDUM_VERSION)) {
        log::error!("failed to write Pi addendum {path:?}: {error}");
        return;
    }
    if let Err(error) = restrict_to_owner(&path) {
        log::error!("failed to restrict permissions on {path:?}: {error}");
    }
}

/// The name Wu registers its MCP server under, and the prefix Pi gives its
/// tools (`mcp__wu__repo_map`).
const PI_MCP_SERVER_NAME: &str = "wu";

fn pi_mcp_config_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("mcp.json")
}

/// The script Wu ships for Pi to call Wu's repository map.
pub(super) fn pi_mcp_server_script(agent_root: &Path) -> PathBuf {
    agent_root
        .join("mcp")
        .join("wu-repo-map")
        .join("server.js")
}

/// Wu's own MCP entry.
///
/// `exposure` must be `direct`: with Pi's default (`codemode`) the tools are
/// only reachable through codemode scripts and are never declared to the model,
/// which makes them look broken.
pub(super) fn pi_mcp_server_entry(agent_root: &Path, node: &Path, agent_dir: &Path) -> Value {
    json!({
        "command": node,
        "args": [pi_mcp_server_script(agent_root)],
        "env": { "PI_CODING_AGENT_DIR": agent_dir },
        "exposure": "direct",
        "description": "Wu's repository map and language-server diagnostics for the open project."
    })
}

/// Adds Wu's server to Pi's `mcp.json` and leaves every other entry alone.
///
/// The file belongs to Pi, not to Wu, so an unreadable one is never replaced:
/// dropping the user's servers to register ours would be a bad trade. Returns
/// the new file contents, or `None` when the existing file must be kept as is.
pub(super) fn merge_mcp_config(existing: Option<&str>, entry: Value) -> Option<String> {
    let mut config = match existing.map(str::trim) {
        None | Some("") => json!({}),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) if value.is_object() => value,
            Ok(_) => {
                log::error!("Pi's mcp.json is not a JSON object; leaving it untouched");
                return None;
            }
            Err(error) => {
                log::error!("Pi's mcp.json is not valid JSON ({error}); leaving it untouched");
                return None;
            }
        },
    };

    let Some(object) = config.as_object_mut() else {
        return None;
    };
    let servers = object.entry("mcpServers").or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        log::error!("Pi's mcp.json has a non-object mcpServers; leaving it untouched");
        return None;
    };
    servers.insert(PI_MCP_SERVER_NAME.to_owned(), entry);

    serde_json::to_string_pretty(&config).ok()
}

/// Registers Wu's repository map with Pi through the agent directory's
/// `mcp.json`. Failing here costs the tool, not the run.
fn write_pi_mcp_config(agent_dir: &Path, agent_root: &Path, node: &Path) {
    let path = pi_mcp_config_path(agent_dir);
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            log::error!("failed to read Pi MCP config {path:?}: {error}");
            return;
        }
    };

    let entry = pi_mcp_server_entry(agent_root, node, agent_dir);
    let Some(merged) = merge_mcp_config(existing.as_deref(), entry) else {
        return;
    };
    if existing.as_deref() == Some(merged.as_str()) {
        return;
    }
    if let Err(error) = std::fs::write(&path, merged) {
        log::error!("failed to write Pi MCP config {path:?}: {error}");
        return;
    }
    if let Err(error) = restrict_to_owner(&path) {
        log::error!("failed to restrict permissions on {path:?}: {error}");
    }
}

pub(super) fn isolated_pi_settings(source: &Value) -> Value {
    let mut settings = source.clone();
    if let Some(object) = settings.as_object_mut() {
        object.remove("packages");
        object.remove("enabledModels");
    }
    settings
}

/// Keep a file or directory inside the Pi home readable only by its owner.
#[cfg(unix)]
pub(super) fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub(super) fn restrict_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn source_pi_agent_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".pi").join("agent"))
}

fn real_home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
}

fn git_identity_from_config(path: &Path) -> (Option<String>, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (None, None),
        Err(error) => {
            log::warn!("failed to read Git config {path:?}: {error}");
            return (None, None);
        }
    };
    let mut in_user_section = false;
    let mut name = None;
    let mut email = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_user_section = line.eq_ignore_ascii_case("[user]");
            continue;
        }
        if !in_user_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').to_owned();
        match key.trim().to_ascii_lowercase().as_str() {
            "name" if name.is_none() => name = Some(value),
            "email" if email.is_none() => email = Some(value),
            _ => {}
        }
    }
    (name, email)
}

/// Git commits made by Pi must keep the user's identity even though its `HOME`
/// is isolated. Explicit variables win; otherwise fall back to the real
/// `~/.gitconfig`, since Git cannot find it below the isolated home.
pub(super) fn git_identity_env() -> Vec<(&'static str, std::ffi::OsString)> {
    let forwarded: Vec<_> = GIT_IDENTITY_VARIABLES
        .iter()
        .filter_map(|variable| std::env::var_os(variable).map(|value| (*variable, value)))
        .collect();
    if !forwarded.is_empty() {
        return forwarded;
    }
    let Some(home) = real_home_dir() else {
        return Vec::new();
    };
    let (name, email) = git_identity_from_config(&home.join(".gitconfig"));
    let mut derived = Vec::with_capacity(GIT_IDENTITY_VARIABLES.len());
    for variable in GIT_IDENTITY_VARIABLES {
        let value = if variable.ends_with("NAME") { &name } else { &email };
        if let Some(value) = value {
            derived.push((variable, value.into()));
        }
    }
    derived
}

/// Copy the user's real Git config into the isolated home, so Git there keeps
/// the credential helper and the proxy the user set up.
///
/// The copy is not refreshed blindly. Pi sees the isolated home as its own
/// `$HOME`, so `git config --global` inside a session edits the copy, and a
/// copy on every launch undid that with no message (issue #22). The copy is now
/// only refreshed while it still holds exactly what the last mirror wrote: a
/// change the user makes outside (a new proxy, a new credential helper) still
/// reaches the sandbox, and an edit made inside survives.
pub(super) fn mirror_git_config(home: &Path) {
    if let Some(source) = real_home_dir().map(|user_home| user_home.join(".gitconfig"))
        && source.is_file()
    {
        mirror_file(&source, &home.join(".gitconfig"), "Git config");
    }
}

/// What the last mirror left behind, so a later launch can tell a change made in
/// the real home from one made inside the sandbox.
struct MirrorRecord {
    /// Digest of the real file that was copied.
    source: String,
    /// Digest of the copy as it was written.
    copy: String,
    /// The copy was already edited when it was adopted, so no later change to
    /// the real file may replace it.
    adopted: bool,
}

/// The bookkeeping file that sits next to a mirrored copy.
pub(super) fn mirror_record_path(copy: &Path) -> PathBuf {
    let mut name = copy.as_os_str().to_owned();
    name.push(".wu-mirror");
    PathBuf::from(name)
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn read_mirror_record(path: &Path) -> Option<MirrorRecord> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            log::warn!("failed to read the mirror record {path:?}: {error}");
            return None;
        }
    };
    let mut source = None;
    let mut copy = None;
    let mut adopted = false;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("source ") {
            source = Some(value.trim().to_owned());
        } else if let Some(value) = line.strip_prefix("copy ") {
            copy = Some(value.trim().to_owned());
        } else if line.trim() == "adopted true" {
            adopted = true;
        }
    }
    match (source, copy) {
        (Some(source), Some(copy)) => Some(MirrorRecord {
            source,
            copy,
            adopted,
        }),
        _ => {
            log::warn!("mirror record {path:?} has no digest pair; treating the copy as unmanaged");
            None
        }
    }
}

fn write_mirror_record(path: &Path, record: &MirrorRecord) -> std::io::Result<()> {
    let mut text = format!("source {}\ncopy {}\n", record.source, record.copy);
    if record.adopted {
        text.push_str("adopted true\n");
    }
    std::fs::write(path, text)?;
    restrict_to_owner(path)
}

/// Stage the new contents next to `path` and rename them into place, so a write
/// that fails partway leaves the previous file untouched. A mirror that fails
/// this way must still match its record, or the next launch reads the damaged
/// copy as a sandbox edit and keeps it forever.
fn write_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    write_file_atomically_with(path, |file| file.write_all(bytes))
}

pub(super) fn write_file_atomically_with(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = directory.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        write(&mut file)?;
        restrict_to_owner(&temporary)?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err()
        && let Err(error) = std::fs::remove_file(&temporary)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("failed to remove temporary file {temporary:?}: {error}");
    }
    result
}

/// Mirror `source` over `copy`, but never over a copy that changed inside the
/// sandbox after the last mirror.
fn mirror_file(source: &Path, copy: &Path, label: &str) {
    let source_bytes = match std::fs::read(source) {
        Ok(bytes) => bytes,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("failed to read the real {label} {source:?}: {error}");
            }
            return;
        }
    };
    mirror_bytes(&source_bytes, source, copy, label);
}

/// The same mirror as `mirror_file`, for a copy whose contents are derived from
/// the source file rather than byte-identical to it.
fn mirror_bytes(source_bytes: &[u8], source: &Path, copy: &Path, label: &str) {
    let source_digest = digest(source_bytes);
    let record_path = mirror_record_path(copy);
    let current = match std::fs::read(copy) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            log::warn!("failed to read the sandbox {label} {copy:?}: {error}");
            return;
        }
    };
    if let Some(current) = &current {
        let current_digest = digest(current);
        match read_mirror_record(&record_path) {
            // The copy still holds what the last mirror wrote, so the sandbox
            // did not touch it and the real file is the source of truth.
            Some(record) if !record.adopted && record.copy == current_digest => {
                if current_digest == source_digest {
                    if record.source != source_digest {
                        let record = MirrorRecord {
                            source: source_digest,
                            copy: current_digest,
                            adopted: false,
                        };
                        if let Err(error) = write_mirror_record(&record_path, &record) {
                            log::warn!("failed to record the mirror of the {label}: {error}");
                        }
                    }
                    return;
                }
            }
            // The copy was edited inside the sandbox, or was adopted as an edit
            // before this bookkeeping existed. Keep it and say so instead of
            // undoing it silently.
            Some(_) => {
                keep_edited_copy(copy, label);
                return;
            }
            // No ledger: a copy written before this bookkeeping existed. Its
            // content cannot say which side changed, but the times can, because
            // `std::fs::copy` stamped the copy with the launch that made it.
            None if current_digest != source_digest => {
                if written_after(copy, source) {
                    // Newer than the real file, so the change came from inside
                    // the sandbox. Keep it and mark it adopted: a ledger that
                    // held the copy's own digest would let a later change to the
                    // real file overwrite this edit. The `copy` slot keeps the
                    // source digest so a build that predates `adopted` also
                    // treats it as edited rather than as its own mirror.
                    keep_edited_copy(copy, label);
                    let record = MirrorRecord {
                        source: source_digest.clone(),
                        copy: source_digest,
                        adopted: true,
                    };
                    if let Err(error) = write_mirror_record(&record_path, &record) {
                        log::warn!("failed to record the adopted {label}: {error}");
                    }
                    return;
                }
                // The real file is the newer one, so the copy is only a stale
                // mirror and this launch refreshes it below.
            }
            None => {}
        }
    }
    if let Err(error) = write_file_atomically(copy, source_bytes) {
        log::warn!("failed to mirror the {label} to {copy:?}: {error}");
        return;
    }
    let record = MirrorRecord {
        source: source_digest,
        copy: digest(source_bytes),
        adopted: false,
    };
    if let Err(error) = write_mirror_record(&record_path, &record) {
        log::warn!("failed to record the mirror of the {label}: {error}");
    }
}

/// Say that a copy edited inside the sandbox is kept, and how to get the mirror
/// back.
fn keep_edited_copy(copy: &Path, label: &str) {
    log::info!(
        "the sandbox {label} {copy:?} was changed inside the sandbox, so the real {label} is not copied over it; delete the copy to mirror it again"
    );
}

/// Whether `copy` was written after `source`, which is how a copy edited inside
/// the sandbox is told apart from a mirror that the real file has since
/// outgrown.
fn written_after(copy: &Path, source: &Path) -> bool {
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    };
    match (modified(copy), modified(source)) {
        (Some(copy_time), Some(source_time)) => copy_time > source_time,
        // Without times, keeping the copy is the safe side: a copy that survives
        // costs one log line, a copy that is dropped is lost work.
        _ => true,
    }
}

/// Import the global Pi config on the first launch, then leave the sandbox
/// copies alone once they were changed there. The per-file ledger is what tells
/// a sandbox edit from an unchanged mirror.
pub(super) fn mirror_pi_config(source_agent: &Path, agent_dir: &Path) {
    for name in ["auth.json", "models.json", "models-store.json"] {
        let source = source_agent.join(name);
        if source.is_file() {
            mirror_file(&source, &agent_dir.join(name), name);
        }
    }
    let settings_source = source_agent.join("settings.json");
    let settings_copy = agent_dir.join("settings.json");
    if settings_source.is_file() {
        mirror_pi_settings(&settings_source, &settings_copy);
    } else if !settings_copy.exists() {
        write_empty_pi_settings(&settings_copy);
    }
}

/// Mirror settings through the same ledger, comparing against what Wu actually
/// writes: globally installed packages and `enabledModels` need `npm` at
/// runtime and are dropped from the sandbox copy.
fn mirror_pi_settings(source: &Path, copy: &Path) {
    let Some(settings) = read_json(source) else {
        return;
    };
    let Ok(text) = serde_json::to_string_pretty(&isolated_pi_settings(&settings)) else {
        log::warn!("failed to serialize the mirrored Pi settings");
        return;
    };
    mirror_bytes(text.as_bytes(), source, copy, "Pi settings");
}

fn write_empty_pi_settings(path: &Path) {
    if let Err(error) = std::fs::write(path, "{}") {
        log::warn!("failed to write Pi settings: {error}");
    }
}

/// Explicitly replace the sandbox copies with the global Pi config, for users
/// who change profiles in cc-switch after making a selection inside WuIDE.
/// Returns the number of files refreshed.
pub fn resync_pi_from_global() -> std::io::Result<usize> {
    let Some(source_agent) = source_pi_agent_dir().filter(|path| path.is_dir()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no global Pi agent directory",
        ));
    };
    let agent_dir = paths::agents_data_dir()
        .join("pi-home")
        .join(".pi")
        .join("agent");
    std::fs::create_dir_all(&agent_dir)?;
    if let Err(error) = restrict_to_owner(&agent_dir) {
        log::warn!("failed to restrict permissions on {agent_dir:?}: {error}");
    }
    let refreshed = force_mirror_pi_config(&source_agent, &agent_dir)?;
    if refreshed == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no Pi config files in the global agent directory",
        ));
    }
    ensure_local_pi_provider(&agent_dir, &agent_dir.join("settings.json"))?;
    Ok(refreshed)
}

pub(super) fn force_mirror_pi_config(source_agent: &Path, agent_dir: &Path) -> std::io::Result<usize> {
    let mut refreshed = 0;
    for name in ["auth.json", "models.json", "models-store.json"] {
        let source = source_agent.join(name);
        if !source.is_file() {
            continue;
        }
        let copy = agent_dir.join(name);
        forget_mirror(&copy)?;
        mirror_file(&source, &copy, name);
        if std::fs::read(&copy)? != std::fs::read(&source)? {
            return Err(std::io::Error::other(format!("failed to refresh Pi {name}")));
        }
        refreshed += 1;
    }
    let settings_source = source_agent.join("settings.json");
    let settings_copy = agent_dir.join("settings.json");
    if settings_source.is_file() {
        forget_mirror(&settings_copy)?;
        mirror_pi_settings(&settings_source, &settings_copy);
        let Some(settings) = read_json(&settings_source) else {
            return Err(std::io::Error::other("failed to read global Pi settings"));
        };
        let expected = serde_json::to_string_pretty(&isolated_pi_settings(&settings))
            .map_err(std::io::Error::other)?;
        if std::fs::read(&settings_copy)? != expected.as_bytes() {
            return Err(std::io::Error::other("failed to refresh Pi settings"));
        }
        refreshed += 1;
    }
    Ok(refreshed)
}

fn forget_mirror(copy: &Path) -> std::io::Result<()> {
    for path in [copy.to_path_buf(), mirror_record_path(copy)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Guarantee the isolated Pi home points at a provider it can actually use.
/// `models.json` is mirrored from cc-switch, so normally a reachable provider
/// is already present; only when none carries a credential do we inject the
/// built-in gateway as a last resort.
fn local_gateway_reachable() -> bool {
    LOCAL_PROVIDER_ADDR
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|addr| {
            std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
        })
}

/// Whether Pi can work with the isolated config as it stands. The first-run
/// setup prompt uses the same test as the provider seeder, so it only appears
/// when Pi has neither a credentialed provider nor a reachable local gateway.
/// This performs a short local socket read, so callers should run it off the
/// UI thread.
pub fn pi_has_usable_credentials() -> bool {
    let agent_dir = paths::agents_data_dir()
        .join("pi-home")
        .join(".pi")
        .join("agent");
    let models = std::fs::read_to_string(agent_dir.join("models.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    models.is_some_and(|models| first_credentialed_provider(&models).is_some())
        || local_gateway_reachable()
}

fn provider_entries(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    if let Some(map) = value.get("providers").and_then(Value::as_object) {
        return Some(map);
    }
    let map = value.as_object()?;
    (!map.contains_key("providers") && !map.is_empty() && map.values().all(Value::is_object))
        .then_some(map)
}

pub(super) fn credentialed_providers(models: &Value) -> impl Iterator<Item = (&String, &Value)> {
    provider_entries(models)
        .into_iter()
        .flat_map(|providers| {
            providers
                .get_key_value(LOCAL_PROVIDER_ID)
                .into_iter()
                .chain(
                    providers
                        .iter()
                        .filter(|(name, _)| name.as_str() != LOCAL_PROVIDER_ID),
                )
        })
        .filter(|(_, entry)| {
            entry
                .get("apiKey")
                .and_then(Value::as_str)
                .is_some_and(|key| !key.trim().is_empty())
        })
}

pub(super) fn first_credentialed_provider(models: &Value) -> Option<(String, Option<String>)> {
    let (name, entry) = credentialed_providers(models).next()?;
    let first_model = entry
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|model| {
            model
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })
        .map(str::to_owned);
    Some((name.clone(), first_model))
}

fn ensure_local_pi_provider(agent_dir: &Path, settings_path: &Path) -> std::io::Result<()> {
    ensure_local_pi_provider_with(agent_dir, settings_path, local_gateway_reachable)
}

pub(super) fn ensure_local_pi_provider_with(
    agent_dir: &Path,
    settings_path: &Path,
    gateway_reachable: impl FnOnce() -> bool,
) -> std::io::Result<()> {
    let models_path = agent_dir.join("models.json");
    let mut models = std::fs::read_to_string(&models_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}));
    if !models.is_object() {
        models = json!({});
    }
    // Pick the provider we will default to: the local gateway if present, else
    // any provider that carries a credential, together with its first model.
    let mut chosen = first_credentialed_provider(&models);

    if chosen.is_none() {
        if !gateway_reachable() {
            log::warn!(
                "Pi has no provider with credentials and no local gateway is \
                 listening at {LOCAL_PROVIDER_ADDR}; leaving Pi config untouched"
            );
            return Ok(());
        }
        if provider_entries(&models).is_some() && models.get("providers").is_none() {
            let previous = std::mem::take(&mut models);
            models = json!({"providers": previous});
        }
        if !models.get("providers").is_some_and(Value::is_object) {
            models["providers"] = json!({});
        }
        models["providers"][LOCAL_PROVIDER_ID] = local_provider_entry();
        write_json_file(&models_path, &models)?;
        chosen = Some((
            LOCAL_PROVIDER_ID.to_owned(),
            Some(PI_DEFAULT_MODEL.to_owned()),
        ));
    }

    let Some((provider, model)) = chosen else {
        return Ok(());
    };

    let mut settings = std::fs::read_to_string(settings_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}));
    if !settings.is_object() {
        settings = json!({});
    }

    // Names Pi treats as known providers, so a cc-switch default we cannot
    // resolve gets corrected while a valid one is left untouched.
    let mut known: Vec<String> = Vec::new();
    if let Some(providers) = provider_entries(&models) {
        known.extend(providers.keys().cloned());
    }
    for name in ["auth.json", "models-store.json"] {
        if let Some(value) = read_json(&agent_dir.join(name)) {
            if let Some(object) = value.as_object() {
                known.extend(object.keys().cloned());
            }
        }
    }

    let configured_provider = settings
        .get("defaultProvider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let configured_model = settings
        .get("defaultModel")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let mut changed = false;
    if !known.iter().any(|name| name == &configured_provider) {
        if let Some(object) = settings.as_object_mut() {
            object.insert("defaultProvider".to_owned(), json!(provider));
            if let Some(model) = &model {
                object.insert("defaultModel".to_owned(), json!(model));
            }
        }
        changed = true;
    } else if configured_model.is_empty() {
        if let (Some(model), Some(object)) = (&model, settings.as_object_mut()) {
            object.insert("defaultModel".to_owned(), json!(model));
            changed = true;
        }
    }
    if changed {
        write_json_file(settings_path, &settings)?;
    }
    Ok(())
}

fn local_provider_entry() -> Value {
    json!({
        "name": LOCAL_PROVIDER_ID,
        "baseUrl": LOCAL_PROVIDER_BASE_URL,
        "api": "openai-completions",
        "apiKey": LOCAL_PROVIDER_API_KEY,
        "models": [
            {
                "id": PI_DEFAULT_MODEL,
                "name": "DeepSeek V4.1 Flash",
                "reasoning": true,
                "input": ["text", "image"],
                "contextWindow": 1_048_576,
                "maxTokens": 384_000
            },
            {
                "id": "auto/glm-5.3-flash",
                "name": "GLM-5.3 Flash",
                "reasoning": true,
                "input": ["text"],
                "contextWindow": 200_000,
                "maxTokens": 32_000
            }
        ]
    })
}

fn write_json_file(path: &Path, value: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
    std::fs::write(path, text)
}

/// Read the real error Pi recorded for a session, because ACP itself only
/// reports `end_turn`. Pi writes the assistant message (with `stopReason` and
/// `errorMessage`) to its native transcript; the ACP bridge maps the session id
/// to that file in `session-map.json`. Returns the error message of the most
/// recent assistant message when that turn ended in an error, else `None`.
pub(super) fn pi_error_message(agent_dir: Option<&Path>, session_id: &str) -> Option<String> {
    let agent_dir = agent_dir?;
    let acp_dir = agent_dir.parent()?.join("pi-acp");
    let map_text = std::fs::read_to_string(acp_dir.join("session-map.json")).ok()?;
    let map: Value = serde_json::from_str(&map_text).ok()?;
    let session_file = map
        .get("sessions")?
        .get(session_id)?
        .get("sessionFile")?
        .as_str()?;
    let transcript = std::fs::read_to_string(session_file).ok()?;
    for line in transcript.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = entry.get("message") else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        // Only the most recent assistant message reflects this turn; stop there
        // rather than reporting an error left over from an earlier turn.
        if message.get("stopReason").and_then(Value::as_str) != Some("error") {
            return None;
        }
        let detail = message
            .get("errorMessage")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        return Some(if detail.is_empty() {
            "unknown error".to_owned()
        } else {
            detail.to_owned()
        });
    }
    None
}
