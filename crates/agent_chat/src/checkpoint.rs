//! File checkpoints for agent turns: what the worktree looked like before the
//! agent could edit it, and how to put it back.
//!
//! A checkpoint is a git tree of the whole worktree, taken in a shadow
//! repository that lives outside the project. The project's own git status,
//! index and object database are never touched: the shadow repository only
//! reads the files. Restoring a checkpoint writes every file back and removes
//! the files that did not exist when it was taken.

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::UNIX_EPOCH,
};
use time::OffsetDateTime;
use util::command::{Command, new_command};

/// Checkpoints kept for one session. Older turns are dropped.
pub const MAX_CHECKPOINTS: usize = 10;

/// What the worktree looked like before one agent turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    /// The turn this checkpoint was taken before, counted from zero.
    pub turn: usize,
    /// Commit id in the shadow repository.
    pub commit: String,
    /// The worktree root the checkpoint was taken in.
    pub root: PathBuf,
    /// The checkout that held `root` when the checkpoint was taken. A restore
    /// refuses when another repository or worktree sits there now. Checkpoints
    /// saved before this was recorded have none.
    #[serde(default)]
    pub checkout: Option<CheckoutId>,
    pub at: i64,
}

/// The checkout that holds one worktree root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutId {
    /// Canonical path of the worktree's git directory.
    pub git_dir: PathBuf,
    /// When that directory was made, in nanoseconds since the Unix epoch, if
    /// the filesystem reports it. A replacement checkout has another value.
    pub created: Option<u64>,
    /// The token in the checkout's identity file. Filesystems that do not say
    /// when a folder was made still have this, and a replacement checkout has
    /// none or another token.
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Files written back from the checkpoint.
    pub restored: usize,
    /// Files deleted because they did not exist when the checkpoint was taken.
    pub removed: usize,
    /// Files that could not be put back, with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// Where shadow repositories live: outside every project, in WuIDE's data dir.
pub fn store_root() -> PathBuf {
    paths::data_dir().join("agent_checkpoints")
}

/// Records what `worktree` looks like now, before `turn` starts.
pub async fn capture(
    store: &Path,
    worktree: &Path,
    session_id: &str,
    turn: usize,
) -> Result<TurnCheckpoint> {
    let root = find_worktree_root(worktree).with_context(|| {
        format!(
            "{} is not in a git worktree, so it cannot get a file checkpoint",
            worktree.to_string_lossy()
        )
    })?;
    // One operation at a time per worktree: its shadow repository has a single
    // index and object database, and two chats may share the same worktree.
    let operation = Operation::begin(store, &root).await;
    let git_dir = operation.git_dir.clone();
    let index = operation.index.clone();
    init_shadow_repo(&git_dir).await?;

    // Stages the worktree as it is now, including untracked files, and honours
    // the project's `.gitignore`.
    run(&root, &git_dir, &index, &["add", "--all"]).await?;
    // A file the project tracks but its `.gitignore` matches is skipped by
    // `add --all`. A restore would then delete it, so add those by force.
    stage_ignored_tracked(&root, &git_dir, &index).await?;
    let tree = run(&root, &git_dir, &index, &["write-tree"]).await?;
    let commit = run(
        &root,
        &git_dir,
        &index,
        &["commit-tree", tree.trim(), "-m", "wu checkpoint"],
    )
    .await?;
    let commit = commit.trim().to_string();
    run(
        &root,
        &git_dir,
        &index,
        &["update-ref", &checkpoint_ref(session_id, turn), &commit],
    )
    .await?;

    prune(&root, &git_dir, &index, session_id).await;

    let checkout = match checkout_id(&root, true).await {
        Ok(checkout) => Some(checkout),
        Err(error) => {
            log::info!("checkpoint without a checkout identity: {error:#}");
            None
        }
    };

    Ok(TurnCheckpoint {
        turn,
        commit,
        root,
        checkout,
        at: OffsetDateTime::now_utc().unix_timestamp(),
    })
}

/// Puts every file back the way it was when `checkpoint` was taken.
pub async fn restore(store: &Path, checkpoint: &TurnCheckpoint) -> Result<RestoreReport> {
    let root = &checkpoint.root;
    // One lease per worktree, shared by every chat: a second restore and every
    // running turn wait for this one to reach its terminal outcome, and this
    // restore waits until no other restore and no turn writes the worktree.
    let _lease = RestoreLease::acquire(root).await;
    if !shadow_git_dir(store, root).is_dir() {
        bail!("no checkpoint store for {}", root.to_string_lossy());
    }
    ensure_same_checkout(root, checkpoint).await?;
    let operation = Operation::begin(store, root).await;
    let git_dir = operation.git_dir.clone();
    let index = operation.index.clone();

    let listed = run(
        root,
        &git_dir,
        &index,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            &checkpoint.commit,
        ],
    )
    .await?;
    let snapshot: HashSet<PathBuf> = paths_from_git(&listed).into_iter().collect();

    run(root, &git_dir, &index, &["read-tree", &checkpoint.commit]).await?;
    run(root, &git_dir, &index, &["checkout-index", "-a", "-f"]).await?;

    // Listed after the checkout puts the checkpoint's ignore rules back: a
    // file the turn hid in `.gitignore` is only visible under the rules it
    // added, and a file those rules already ignored is one the turn did not
    // create.
    let current = run_project(
        root,
        &["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
    )
    .await?;

    let mut report = RestoreReport {
        restored: snapshot.len(),
        ..RestoreReport::default()
    };
    for path in paths_from_git(&current) {
        if snapshot.contains(&path) {
            continue;
        }
        let Some(absolute) = safe_join(root, &path) else {
            report.failed.push((path, "the path leaves the worktree".to_string()));
            continue;
        };
        if has_symlinked_parent(root, &path) {
            // Removing through a symlinked folder could delete a file outside
            // the worktree. Report it instead of guessing.
            report
                .failed
                .push((path, "a folder on its path is a symlink".to_string()));
            continue;
        }
        match std::fs::remove_file(&absolute) {
            Ok(()) => report.removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => report.failed.push((path, error.to_string())),
        }
    }

    Ok(report)
}

/// Returns the worktree that contains `start`, if there is one.
pub fn find_worktree_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|ancestor| matches!(ancestor.join(".git").try_exists(), Ok(true)))
        .map(|ancestor| ancestor.to_path_buf())
}

/// Drops all but the newest [`MAX_CHECKPOINTS`] turns of one session.
async fn prune(root: &Path, git_dir: &Path, index: &Path, session_id: &str) {
    let prefix = format!("refs/checkpoints/{session_id}/");
    let Ok(refs) = run(
        root,
        git_dir,
        index,
        &["for-each-ref", "--format=%(refname)", &prefix],
    )
    .await
    else {
        return;
    };

    let mut turns: Vec<(usize, String)> = refs
        .lines()
        .filter_map(|line| {
            let turn = line.rsplit('/').next()?.parse::<usize>().ok()?;
            Some((turn, line.trim().to_string()))
        })
        .collect();
    turns.sort_unstable();

    let mut dropped_any = false;
    for (_, reference) in turns.iter().rev().skip(MAX_CHECKPOINTS) {
        if run(root, git_dir, index, &["update-ref", "-d", reference])
            .await
            .is_ok()
        {
            dropped_any = true;
        }
    }

    if dropped_any {
        // The refs are gone, so the objects are safe to drop. A failure here
        // only leaves the pruned objects on disk, but say so in the log.
        if let Err(error) = run(root, git_dir, index, &["gc", "--quiet", "--prune=now"]).await {
            log::info!("could not drop pruned checkpoints: {error:#}");
        }
    }
}

fn checkpoint_ref(session_id: &str, turn: usize) -> String {
    format!("refs/checkpoints/{session_id}/{turn}")
}

/// The shadow repository that holds the checkpoints of one worktree.
pub fn shadow_git_dir(store: &Path, root: &Path) -> PathBuf {
    store.join(worktree_key(root)).join("repo.git")
}

/// A stable name for a worktree, so its shadow repository is reused across runs.
fn worktree_key(root: &Path) -> String {
    // FNV-1a: deterministic across runs and machines, unlike `DefaultHasher`.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in root.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

async fn init_shadow_repo(git_dir: &Path) -> Result<()> {
    if git_dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = git_dir.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut command = new_command("git");
    clear_repository_environment(&mut command);
    command
        .arg("init")
        .arg("--bare")
        .arg("--quiet")
        .arg(git_dir);
    let output = command.output().await.context("creating the shadow repo")?;
    if !output.status.success() {
        bail!(
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// One capture or restore in the shadow repository of one worktree.
///
/// It holds the worktree's lock for as long as it lives and owns the index file
/// git uses, so operations never share an index or interleave their commands.
struct Operation {
    git_dir: PathBuf,
    index: PathBuf,
    _lock: tokio::sync::OwnedMutexGuard<()>,
}

impl Operation {
    async fn begin(store: &Path, root: &Path) -> Self {
        let git_dir = shadow_git_dir(store, root);
        let lock = repo_lock(&git_dir).lock_owned().await;
        let index = git_dir.join(format!("wuide-index-{}", uuid::Uuid::new_v4()));
        Self {
            git_dir,
            index,
            _lock: lock,
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.index)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::debug!("could not remove {}: {error}", self.index.display());
        }
    }
}

/// The lock of one shadow repository, shared by every chat that uses it.
fn repo_lock(git_dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(Default::default);
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .entry(git_dir.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// The gate of one worktree: the lease a restore holds alone, the lease every
/// running turn holds, and flags every chat can read while they are held.
struct WorktreeGate {
    lease: Arc<tokio::sync::RwLock<()>>,
    restoring: Arc<AtomicBool>,
    running: Arc<AtomicUsize>,
}

fn worktree_gate(root: &Path) -> Arc<WorktreeGate> {
    static GATES: OnceLock<Mutex<HashMap<PathBuf, Arc<WorktreeGate>>>> = OnceLock::new();
    let gates = GATES.get_or_init(Default::default);
    let mut gates = gates
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gates
        .entry(gate_key(root))
        .or_insert_with(|| {
            Arc::new(WorktreeGate {
                lease: Arc::new(tokio::sync::RwLock::new(())),
                restoring: Arc::new(AtomicBool::new(false)),
                running: Arc::new(AtomicUsize::new(0)),
            })
        })
        .clone()
}

/// The name of a worktree, so two spellings of one folder share a gate.
fn gate_key(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// A worktree's restore lease.
///
/// Only one restore writes a worktree at a time, whichever chat asks for it,
/// and the lease is held until that restore reaches its terminal outcome. A
/// restore also waits for every running turn of the worktree to end.
pub struct RestoreLease {
    _lease: tokio::sync::OwnedRwLockWriteGuard<()>,
    restoring: Arc<AtomicBool>,
}

impl RestoreLease {
    /// Takes the lease, waiting while another restore or a turn holds it.
    pub async fn acquire(root: &Path) -> RestoreLease {
        let gate = worktree_gate(root);
        let lease = gate.lease.clone().write_owned().await;
        gate.restoring.store(true, Ordering::SeqCst);
        RestoreLease {
            _lease: lease,
            restoring: gate.restoring.clone(),
        }
    }
}

impl Drop for RestoreLease {
    fn drop(&mut self) {
        self.restoring.store(false, Ordering::SeqCst);
    }
}

/// A worktree lease held by one agent run while it can edit files.
///
/// Every running turn of a worktree holds it, so a restore waits for all of
/// them to end. Two turns of the same worktree can run at the same time.
pub struct RunLease {
    _lease: tokio::sync::OwnedRwLockReadGuard<()>,
    running: Arc<AtomicUsize>,
}

impl RunLease {
    /// Takes the lease, waiting while a restore writes the worktree.
    pub async fn acquire(root: &Path) -> RunLease {
        let gate = worktree_gate(root);
        let lease = gate.lease.clone().read_owned().await;
        gate.running.fetch_add(1, Ordering::SeqCst);
        RunLease {
            _lease: lease,
            running: gate.running.clone(),
        }
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Reads whether a restore writes one worktree, without looking the worktree
/// up again.
#[derive(Clone)]
pub struct RestoreState(Arc<WorktreeGate>);

impl RestoreState {
    /// True while a restore writes the worktree, from any chat in this app.
    pub fn in_progress(&self) -> bool {
        self.0.restoring.load(Ordering::SeqCst)
    }

    /// True while a turn of the worktree can edit files, from any chat.
    pub fn running(&self) -> bool {
        self.0.running.load(Ordering::SeqCst) > 0
    }
}

/// Looks `root` up once, so a view can ask every frame without another lookup.
pub fn restore_state(root: &Path) -> RestoreState {
    RestoreState(worktree_gate(root))
}

/// True while a restore writes `root`, from any chat in this app.
pub fn restore_in_progress(root: &Path) -> bool {
    restore_state(root).in_progress()
}

/// True while a turn of `root` can edit files, from any chat in this app.
pub fn run_in_progress(root: &Path) -> bool {
    restore_state(root).running()
}

/// Names the checkout that holds `root` now.
async fn checkout_id(root: &Path, record: bool) -> Result<CheckoutId> {
    let git_dir = run_project(root, &["rev-parse", "--absolute-git-dir"]).await?;
    let git_dir = PathBuf::from(git_dir.trim());
    let git_dir = std::fs::canonicalize(&git_dir).unwrap_or(git_dir);
    let created = std::fs::metadata(&git_dir)
        .with_context(|| format!("reading {}", git_dir.display()))?
        .created()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|age| u64::try_from(age.as_nanos()).unwrap_or(u64::MAX));
    // Only a filesystem that does not report when the git folder was made
    // leaves a mark there. Every other one keeps the user's `.git` untouched;
    // a mark that is already there is still read.
    let token = checkout_token(&git_dir, record && created.is_none());
    Ok(CheckoutId {
        git_dir,
        created,
        token,
    })
}

/// The file in a git directory that names this checkout when its filesystem
/// does not say when the folder was made. Only a capture on such a filesystem
/// makes it; a restore reads it and never writes into a checkout it does not
/// know.
const CHECKOUT_TOKEN_FILE: &str = "wuide-checkout";

fn checkout_token(git_dir: &Path, record: bool) -> Option<String> {
    let path = git_dir.join(CHECKOUT_TOKEN_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(text.trim().to_string()).filter(|token| !token.is_empty()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && record => {
            let token = uuid::Uuid::new_v4().to_string();
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    if let Err(error) = std::io::Write::write_all(&mut file, token.as_bytes()) {
                        log::info!("could not write {}: {error}", path.display());
                        return None;
                    }
                    Some(token)
                }
                // Another capture of the same checkout wrote it first.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    checkout_token(git_dir, false)
                }
                Err(error) => {
                    log::info!("could not write {}: {error}", path.display());
                    None
                }
            }
        }
        Err(error) => {
            log::debug!("could not read {}: {error}", path.display());
            None
        }
    }
}

/// Refuses the restore when another repository or worktree now holds the root.
async fn ensure_same_checkout(root: &Path, checkpoint: &TurnCheckpoint) -> Result<()> {
    let Some(expected) = &checkpoint.checkout else {
        // Taken before checkouts were recorded; the path is all there is.
        return Ok(());
    };
    let current = checkout_id(root, false).await?;
    if same_checkout(expected, &current) {
        return Ok(());
    }
    bail!(
        "the checkpoint belongs to another checkout, so {} is left alone",
        root.to_string_lossy()
    )
}

fn same_checkout(expected: &CheckoutId, current: &CheckoutId) -> bool {
    if expected.git_dir != current.git_dir {
        return false;
    }
    // A creation time decides when both sides have one. It does not when a
    // filesystem does not report it, so the token decides then.
    match (expected.created, current.created) {
        (Some(expected), Some(current)) => expected == current,
        _ => match (&expected.token, &current.token) {
            (Some(expected), Some(current)) => expected == current,
            // Neither side has a creation time and neither has a token, so the
            // path is all there is.
            (None, None) => expected.created.is_none() && current.created.is_none(),
            // A token on one side only: the two cannot be shown to be the
            // same checkout, so the files stay alone.
            _ => false,
        },
    }
}

/// Adds the files the project tracks but its `.gitignore` matches, so they are
/// in the snapshot and a restore leaves them alone.
async fn stage_ignored_tracked(worktree: &Path, git_dir: &Path, index: &Path) -> Result<()> {
    let listed = run_project(
        worktree,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ],
    )
    .await?;
    let paths = paths_from_git(&listed);
    if paths.is_empty() {
        return Ok(());
    }
    let mut command = shadow_command(worktree, git_dir, index);
    command.args(["add", "-f", "--"]);
    let mut staged_any = false;
    for path in &paths {
        match std::fs::symlink_metadata(worktree.join(path)) {
            Ok(_) => {
                command.arg(path);
                staged_any = true;
            }
            // `ls-files --cached` also lists tracked files deleted from the
            // worktree, and `add -f` fails on a path that does not exist, which
            // would drop the whole checkpoint.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        }
    }
    if !staged_any {
        return Ok(());
    }
    finish(&mut command, &["add", "-f"])
        .await
        .map(|_| ())
}

/// Runs git against the shadow repository, with the project as its worktree.
async fn run(worktree: &Path, git_dir: &Path, index: &Path, args: &[&str]) -> Result<String> {
    let mut command = shadow_command(worktree, git_dir, index);
    command.args(args);
    finish(&mut command, args).await
}

/// Git variables that point a command at another repository. The shadow
/// repository and the project must not inherit them from whoever started WuIDE.
const REPOSITORY_ENVIRONMENT: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

fn clear_repository_environment(command: &mut Command) {
    for name in REPOSITORY_ENVIRONMENT {
        command.env_remove(name);
    }
}

fn shadow_command(worktree: &Path, git_dir: &Path, index: &Path) -> Command {
    let mut command = new_command("git");
    clear_repository_environment(&mut command);
    command
        .arg("--git-dir")
        .arg(git_dir)
        .arg("--work-tree")
        .arg(worktree)
        .args([
            "-c",
            "user.name=WuIDE",
            "-c",
            "user.email=checkpoint@wuide.invalid",
        ])
        .args(["-c", "gc.auto=0"])
        // A user-wide `core.autocrlf` must not rewrite the bytes this checkout
        // writes back, and the shadow repository stores the worktree as it is.
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
        .env("GIT_INDEX_FILE", index)
        .current_dir(worktree);
    command
}

async fn finish(command: &mut Command, args: &[&str]) -> Result<String> {
    let output = command
        .output()
        .await
        .with_context(|| format!("running git {args:?}"))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs git against the project's own repository, read only.
async fn run_project(worktree: &Path, args: &[&str]) -> Result<String> {
    let mut command = new_command("git");
    clear_repository_environment(&mut command);
    command.args(args).current_dir(worktree);
    let output = command
        .output()
        .await
        .with_context(|| format!("running git {args:?}"))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn paths_from_git(listed: &str) -> Vec<PathBuf> {
    listed
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// True when a folder between `root` and `path` is a symlink, so removing the
/// file could reach outside the worktree.
fn has_symlinked_parent(root: &Path, path: &Path) -> bool {
    let mut current = root.to_path_buf();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        if components.peek().is_none() {
            // The file itself: removing a symlink removes only the link.
            return false;
        }
        let Component::Normal(name) = component else {
            return true;
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Joins a repository-relative path, refusing anything that would leave the
/// worktree.
fn safe_join(root: &Path, path: &Path) -> Option<PathBuf> {
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;

    #[allow(
        clippy::disallowed_methods,
        reason = "a test helper that must finish before the assertions"
    )]
    fn git_output(directory: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=tests", "-c", "user.email=tests@example.com"])
            .args(args)
            .current_dir(directory)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn git(directory: &Path, args: &[&str]) {
        git_output(directory, args);
    }

    fn init_repo(directory: &Path) {
        std::fs::create_dir_all(directory).unwrap();
        git(directory, &["init", "--quiet"]);
    }

    fn written(directory: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(directory.join(name)).ok()
    }

    /// Polls `future` for a while and says whether it finished.
    fn finishes_within<F: std::future::Future>(
        future: &mut std::pin::Pin<&mut F>,
        wait: std::time::Duration,
    ) -> bool {
        let deadline = std::time::Instant::now() + wait;
        while std::time::Instant::now() < deadline {
            if future.as_mut().now_or_never().is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[gpui::test]
    async fn restores_tracked_untracked_and_deleted_files(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("tracked.txt"), "one").unwrap();
        git(project.path(), &["add", "tracked.txt"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);

        // Before the turn: one modified file and one new, untracked file.
        std::fs::write(project.path().join("tracked.txt"), "edited before").unwrap();
        std::fs::write(project.path().join("untracked.txt"), "kept").unwrap();

        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");

        // The turn makes a mess: both files are rewritten and a third appears.
        std::fs::write(project.path().join("tracked.txt"), "broken").unwrap();
        std::fs::write(project.path().join("untracked.txt"), "broken").unwrap();
        std::fs::write(project.path().join("created.txt"), "new").unwrap();

        let report = restore(store.path(), &checkpoint)
            .await
            .expect("the checkpoint is restored");

        assert_eq!(written(project.path(), "tracked.txt").as_deref(), Some("edited before"));
        assert_eq!(written(project.path(), "untracked.txt").as_deref(), Some("kept"));
        assert_eq!(written(project.path(), "created.txt"), None);
        assert_eq!(report.restored, 2);
        assert_eq!(report.removed, 1);
        assert!(report.failed.is_empty());
    }

    #[gpui::test]
    async fn the_project_repository_is_left_alone(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "a").unwrap();
        git(project.path(), &["add", "a.txt"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);
        std::fs::write(project.path().join("dirty.txt"), "dirty").unwrap();

        let before = git_output(project.path(), &["status", "--porcelain"]);

        capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");

        let after = git_output(project.path(), &["status", "--porcelain"]);
        assert_eq!(before, after, "the project's git status must not change");

        let refs = git_output(project.path(), &["for-each-ref", "refs/checkpoints"]);
        assert!(refs.is_empty(), "checkpoints live outside the project");
    }

    #[gpui::test]
    async fn a_tracked_file_its_gitignore_matches_survives_a_restore(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(project.path().join("secret.log"), "keep me").unwrap();
        git(project.path(), &["add", ".gitignore"]);
        // A tracked file stays tracked even when `.gitignore` matches it.
        git(project.path(), &["add", "-f", "secret.log"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);

        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");

        // The turn changes another file and never touches `secret.log`.
        std::fs::write(project.path().join(".gitignore"), "*.log\n*.tmp\n").unwrap();
        std::fs::write(project.path().join("created.txt"), "new").unwrap();

        let report = restore(store.path(), &checkpoint)
            .await
            .expect("the checkpoint is restored");

        assert_eq!(
            written(project.path(), "secret.log").as_deref(),
            Some("keep me"),
            "a restore must keep an ignored file the turn never changed"
        );
        assert_eq!(
            written(project.path(), ".gitignore").as_deref(),
            Some("*.log\n")
        );
        assert_eq!(written(project.path(), "created.txt"), None);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    #[gpui::test]
    async fn a_file_the_turn_hid_in_gitignore_is_removed(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".gitignore"), "keep.tmp\n").unwrap();
        git(project.path(), &["add", ".gitignore"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);

        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");

        // The turn creates a file and hides it from git at the same time.
        std::fs::write(project.path().join(".gitignore"), "keep.tmp\nnew.txt\n").unwrap();
        std::fs::write(project.path().join("new.txt"), "new").unwrap();

        let report = restore(store.path(), &checkpoint)
            .await
            .expect("the checkpoint is restored");

        assert_eq!(
            written(project.path(), "new.txt"),
            None,
            "a file only the turn's new ignore rule hid must be removed"
        );
        assert_eq!(
            written(project.path(), ".gitignore").as_deref(),
            Some("keep.tmp\n")
        );
        assert_eq!(report.removed, 1);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    #[gpui::test]
    async fn a_tracked_file_deleted_before_the_capture_does_not_abort_it(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(project.path().join("secret.log"), "gone").unwrap();
        git(project.path(), &["add", ".gitignore"]);
        git(project.path(), &["add", "-f", "secret.log"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);
        // The tracked file is gone, but the project index still lists it.
        std::fs::remove_file(project.path().join("secret.log")).unwrap();

        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("a deleted tracked file must not abort the checkpoint");

        let report = restore(store.path(), &checkpoint)
            .await
            .expect("the checkpoint is restored");
        assert_eq!(written(project.path(), "secret.log"), None);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    #[gpui::test]
    async fn the_worktree_lease_lets_one_restore_run_at_a_time(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");
        std::fs::write(project.path().join("a.txt"), "after").unwrap();

        // Another chat of the same worktree holds the lease.
        let lease = RestoreLease::acquire(project.path()).await;
        assert!(
            restore_in_progress(project.path()),
            "every chat can see that a restore runs"
        );
        let mut second = Box::pin(RestoreLease::acquire(project.path()));
        assert!(
            second.as_mut().now_or_never().is_none(),
            "a second restore must wait while the worktree lease is taken"
        );
        drop(second);

        // A restore on another thread has time to run, but the lease must keep
        // it off the files.
        let (sender, receiver) = std::sync::mpsc::channel();
        let store_path = store.path().to_path_buf();
        let checkpoint_for_thread = checkpoint.clone();
        let worker = std::thread::spawn(move || {
            let report = futures::executor::block_on(restore(&store_path, &checkpoint_for_thread));
            let _ = sender.send(report);
        });
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("after"),
            "a restore must not write while another chat holds the lease"
        );

        drop(lease);
        let report = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the restore finishes once the lease is free")
            .expect("the restore runs");
        worker.join().ok();
        assert!(
            !restore_in_progress(project.path()),
            "the lease is free again once the restore ends"
        );
        assert_eq!(written(project.path(), "a.txt").as_deref(), Some("before"));
        assert_eq!(report.restored, 1);
    }

    #[gpui::test]
    async fn a_turn_start_waits_for_the_lease(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();

        // A turn start takes the run lease, so it cannot begin while a restore
        // holds the worktree.
        let lease = RestoreLease::acquire(project.path()).await;
        let mut waiting = Box::pin(RunLease::acquire(project.path()));
        assert!(
            waiting.as_mut().now_or_never().is_none(),
            "a turn must not start while a restore holds the lease"
        );

        drop(lease);
        assert!(
            waiting.as_mut().now_or_never().is_some(),
            "the turn starts once the restore ends"
        );
    }

    #[gpui::test]
    async fn a_restore_waits_for_a_running_turn(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");
        std::fs::write(project.path().join("a.txt"), "after").unwrap();

        // Two chats of this worktree run a turn each.
        let first = RunLease::acquire(project.path()).await;
        let second = RunLease::acquire(project.path()).await;
        assert!(
            run_in_progress(project.path()),
            "every chat can see that a turn runs"
        );
        // A restore that is not held back finishes in well under these times.
        let mut restore = Box::pin(restore(store.path(), &checkpoint));
        assert!(
            !finishes_within(&mut restore.as_mut(), std::time::Duration::from_millis(1500)),
            "a restore must not finish while a turn runs"
        );

        drop(first);
        assert!(
            !finishes_within(&mut restore.as_mut(), std::time::Duration::from_millis(800)),
            "a restore must wait for every running turn"
        );
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("after"),
            "a restore must not write while a turn runs"
        );

        drop(second);
        let report = restore
            .await
            .expect("the restore runs once every turn has ended");
        assert!(!run_in_progress(project.path()));
        assert_eq!(written(project.path(), "a.txt").as_deref(), Some("before"));
        assert_eq!(report.restored, 1);
    }

    #[gpui::test]
    async fn a_checkpoint_from_another_checkout_is_not_restored(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");
        assert!(
            checkpoint.checkout.is_some(),
            "a checkpoint names the checkout it was taken in"
        );

        // Another repository takes over the same path.
        std::fs::remove_dir_all(project.path().join(".git")).unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "someone else's work").unwrap();

        let error = restore(store.path(), &checkpoint)
            .await
            .expect_err("a restore must refuse another checkout");
        assert!(
            error.to_string().contains("another checkout"),
            "{error:#}"
        );
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("someone else's work"),
            "the other checkout's files must stay as they are"
        );
    }

    #[gpui::test]
    async fn a_checkpoint_without_a_creation_time_still_refuses_another_checkout(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let mut checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .expect("the checkpoint is taken");
        let checkout = checkpoint.checkout.as_mut().unwrap();
        if checkout.created.is_some() {
            assert!(
                checkout.token.is_none(),
                "a filesystem that reports creation time leaves the git folder alone"
            );
            assert!(
                !checkout.git_dir.join(CHECKOUT_TOKEN_FILE).exists(),
                "no identity file is written where the creation time is known"
            );
        }
        // A filesystem that does not say when the git folder was made.
        let git_dir = checkout.git_dir.clone();
        checkout.created = None;
        if checkout.token.is_none() {
            checkout.token = checkout_token(&git_dir, true);
        }
        assert!(
            checkout.token.is_some(),
            "the checkout has an identity file of its own"
        );

        restore(store.path(), &checkpoint)
            .await
            .expect("the same checkout is restored without a creation time");
        assert_eq!(written(project.path(), "a.txt").as_deref(), Some("before"));

        // Another repository takes over the same path.
        std::fs::write(project.path().join("a.txt"), "someone else's work").unwrap();
        std::fs::remove_dir_all(project.path().join(".git")).unwrap();
        init_repo(project.path());

        let error = restore(store.path(), &checkpoint)
            .await
            .expect_err("a restore must refuse another checkout");
        assert!(
            error.to_string().contains("another checkout"),
            "{error:#}"
        );
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("someone else's work"),
            "the other checkout's files must stay as they are"
        );
    }

    #[test]
    fn a_token_on_one_side_only_is_not_the_same_checkout() {
        let git_dir = PathBuf::from("/repo/.git");
        let id = |created: Option<u64>, token: Option<&str>| CheckoutId {
            git_dir: git_dir.clone(),
            created,
            token: token.map(str::to_string),
        };
        // A creation time decides when both sides have one.
        assert!(same_checkout(&id(Some(1), None), &id(Some(1), Some("a"))));
        assert!(same_checkout(&id(Some(1), None), &id(Some(1), None)));
        assert!(!same_checkout(&id(Some(1), None), &id(Some(2), None)));
        // Where it does not, the token decides.
        assert!(same_checkout(&id(None, Some("a")), &id(None, Some("a"))));
        assert!(same_checkout(&id(None, Some("a")), &id(Some(1), Some("a"))));
        assert!(!same_checkout(&id(None, Some("a")), &id(None, Some("b"))));
        // A token on one side only is never accepted.
        assert!(!same_checkout(&id(None, Some("a")), &id(None, None)));
        assert!(!same_checkout(&id(None, None), &id(None, Some("a"))));
        assert!(!same_checkout(&id(Some(1), None), &id(None, Some("a"))));
        assert!(!same_checkout(&id(None, Some("a")), &id(Some(1), None)));
        // Without a creation time or a token, only the path is compared.
        assert!(same_checkout(&id(None, None), &id(None, None)));
        assert!(!same_checkout(&id(Some(1), None), &id(None, None)));
        // Another git folder is another checkout.
        let other = CheckoutId {
            git_dir: PathBuf::from("/other/.git"),
            created: Some(1),
            token: None,
        };
        assert!(!same_checkout(&id(Some(1), None), &other));
    }

    #[gpui::test]
    async fn only_the_newest_checkpoints_are_kept(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();

        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "a").unwrap();

        for turn in 0..MAX_CHECKPOINTS + 3 {
            capture(store.path(), project.path(), "session-a", turn)
                .await
                .expect("the checkpoint is taken");
        }

        let git_dir = shadow_git_dir(store.path(), project.path());
        let refs = git_output(
            project.path(),
            &[
                "--git-dir",
                git_dir.to_str().unwrap(),
                "for-each-ref",
                "--format=%(refname)",
                "refs/checkpoints/session-a/",
            ],
        );
        assert_eq!(refs.lines().count(), MAX_CHECKPOINTS);
        assert!(!refs.contains("/0"));
        assert!(!refs.contains("/2"));
        assert!(refs.contains("/12"));
    }
}
