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
    sync::{Arc, Mutex, OnceLock},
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
    pub at: i64,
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

    Ok(TurnCheckpoint {
        turn,
        commit,
        root,
        at: OffsetDateTime::now_utc().unix_timestamp(),
    })
}

/// Puts every file back the way it was when `checkpoint` was taken.
pub async fn restore(store: &Path, checkpoint: &TurnCheckpoint) -> Result<RestoreReport> {
    let root = &checkpoint.root;
    if !shadow_git_dir(store, root).is_dir() {
        bail!("no checkpoint store for {}", root.to_string_lossy());
    }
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
