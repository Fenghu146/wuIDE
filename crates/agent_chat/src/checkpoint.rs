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
    /// Commit id in the shadow repository, or a retained recovery ref.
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
    let checkout = checkout_id(&root, true).await?;
    if root.to_str().is_none() || checkout.git_dir.to_str().is_none() {
        bail!("checkpoint paths cannot be persisted as UTF-8");
    }

    stage_worktree(&root, &git_dir, &index).await?;
    let commit = commit_tree(&root, &git_dir, &index, "wu checkpoint").await?;
    verify_checkout(&root, &checkout).await?;
    run(
        &root,
        &git_dir,
        &index,
        &[
            "update-ref",
            &checkpoint_ref(session_id, turn, &commit),
            &commit,
        ],
    )
    .await?;

    Ok(TurnCheckpoint {
        turn,
        commit,
        root,
        checkout: Some(checkout),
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
    let operation = Operation::begin(store, root).await;
    let git_dir = operation.git_dir.clone();
    let index = operation.index.clone();

    let snapshot = tree_inventory(root, &git_dir, &index, &checkpoint.commit).await?;

    ensure_same_checkout(root, checkpoint).await?;
    verify_restore_paths(root, &snapshot)?;

    let recovery = RecoveryPoint::create(&operation, checkpoint, &snapshot).await?;
    let result = restore_with_recovery(&operation, checkpoint, &snapshot, &recovery).await;
    match result {
        Ok(report) if report.failed.is_empty() => {
            recovery.discard(&operation, root).await;
            Ok(report)
        }
        Ok(report) => {
            for (path, reason) in &report.failed {
                log::warn!(
                    "checkpoint restore could not remove {}: {reason}",
                    path.display()
                );
            }
            log::warn!(
                "partially restored checkpoint; recovery snapshot: {}",
                recovery.manifest.display()
            );
            Ok(report)
        }
        Err(error) => Err(error.context(format!(
            "restore interrupted; recovery snapshot: {}",
            recovery.manifest.display()
        ))),
    }
}

async fn restore_with_recovery(
    operation: &Operation,
    checkpoint: &TurnCheckpoint,
    snapshot: &TreeInventory,
    recovery: &RecoveryPoint,
) -> Result<RestoreReport> {
    let root = &checkpoint.root;
    let git_dir = &operation.git_dir;
    let index = &operation.index;
    run(root, git_dir, index, &["read-tree", &checkpoint.commit]).await?;
    ensure_same_checkout(root, checkpoint).await?;
    verify_restore_paths(root, snapshot)?;
    run(root, git_dir, index, &["checkout-index", "-a", "-f"]).await?;
    ensure_same_checkout(root, checkpoint).await?;

    // Apply the checkpoint's ignore rules before inspecting deletion candidates.
    // A turn may have hidden new files using its own .gitignore. They were not
    // in the original inventory, so back them up before deleting any of them.
    let current = worktree_inventory(root).await?;
    recovery
        .retain_deletion_candidates(operation, checkpoint, snapshot, &current)
        .await?;

    ensure_same_checkout(root, checkpoint).await?;
    let mut report = RestoreReport {
        restored: snapshot.paths.len() - snapshot.gitlinks.len(),
        ..RestoreReport::default()
    };
    for path in paths_from_git(&current)? {
        if snapshot.paths.contains(&path) {
            continue;
        }
        let absolute = match checked_path(root, &path) {
            Ok(path) => path,
            Err(error) => {
                report.failed.push((path, error.to_string()));
                continue;
            }
        };
        match std::fs::remove_file(&absolute) {
            Ok(()) => report.removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => report.failed.push((path, error.to_string())),
        }
    }

    Ok(report)
}

/// Refuse collisions before Git can replace a directory or its parent.
fn verify_restore_paths(root: &Path, snapshot: &TreeInventory) -> Result<()> {
    for path in &snapshot.paths {
        let absolute = checked_path(root, path)?;
        if !snapshot.gitlinks.contains(path)
            && std::fs::symlink_metadata(&absolute).is_ok_and(|metadata| metadata.is_dir())
        {
            bail!(
                "restore would replace a directory at {}",
                absolute.display()
            );
        }
    }
    Ok(())
}

struct TreeInventory {
    paths: HashSet<PathBuf>,
    gitlinks: HashSet<PathBuf>,
    names: Vec<u8>,
}

async fn tree_inventory(
    root: &Path,
    git_dir: &Path,
    index: &Path,
    commit: &str,
) -> Result<TreeInventory> {
    let listed = run_bytes(root, git_dir, index, &["ls-tree", "-r", "-z", commit]).await?;
    let mut inventory = TreeInventory {
        paths: HashSet::new(),
        gitlinks: HashSet::new(),
        names: Vec::new(),
    };
    for entry in git_paths(&listed) {
        let tab = entry
            .iter()
            .position(|&byte| byte == b'\t')
            .context("invalid shadow tree entry")?;
        let (metadata, name) = entry.split_at(tab);
        let name = &name[1..];
        let path = git_path(name)?;
        if metadata.starts_with(b"160000 ") {
            inventory.gitlinks.insert(path.clone());
        } else {
            inventory.names.extend_from_slice(name);
            inventory.names.push(0);
        }
        inventory.paths.insert(path);
    }
    Ok(inventory)
}

struct RecoveryPoint {
    reference: String,
    manifest: PathBuf,
}

impl RecoveryPoint {
    async fn create(
        operation: &Operation,
        checkpoint: &TurnCheckpoint,
        snapshot: &TreeInventory,
    ) -> Result<Self> {
        let root = &checkpoint.root;
        let git_dir = &operation.git_dir;
        let index = operation.recovery_index();
        let mut paths = worktree_inventory(root).await?;
        // The current rules may ignore a path the checkpoint is about to
        // overwrite. Back up that exact path too, without scanning ignored
        // trees or copying unrelated local secrets.
        paths.extend_from_slice(&snapshot.names);
        stage_listed(root, git_dir, &index, &paths).await?;
        let commit = commit_tree(root, git_dir, &index, "wu restore recovery").await?;
        ensure_same_checkout(root, checkpoint).await?;

        let id = uuid::Uuid::new_v4();
        let reference = format!("refs/checkpoint-recovery/{id}");
        let directory = git_dir
            .parent()
            .context("missing checkpoint store parent")?
            .join("recoveries");
        std::fs::create_dir_all(&directory)?;
        let manifest = directory.join(format!("{id}.json"));
        let saved = TurnCheckpoint {
            turn: checkpoint.turn,
            commit: reference.clone(),
            root: root.clone(),
            checkout: checkpoint.checkout.clone(),
            at: OffsetDateTime::now_utc().unix_timestamp(),
        };
        let json = serde_json::to_vec_pretty(&saved)?;
        let temporary = manifest.with_extension("tmp");
        let publication = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            std::io::Write::write_all(&mut file, &json)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, &manifest)
        })();
        if let Err(error) = publication {
            remove_recovery_manifest(&temporary);
            return Err(error.into());
        }
        if let Err(error) = run(root, git_dir, &index, &["update-ref", &reference, &commit]).await {
            remove_recovery_manifest(&manifest);
            return Err(error);
        }
        log::info!("restore recovery snapshot: {}", manifest.display());
        Ok(Self {
            reference,
            manifest,
        })
    }

    async fn retain_deletion_candidates(
        &self,
        operation: &Operation,
        checkpoint: &TurnCheckpoint,
        snapshot: &TreeInventory,
        current: &[u8],
    ) -> Result<()> {
        let root = &checkpoint.root;
        let git_dir = &operation.git_dir;
        let index = operation.recovery_index();
        let backed_up = tree_inventory(root, git_dir, &index, &self.reference).await?;
        let mut extra = Vec::new();
        for bytes in git_paths(current) {
            let path = git_path(bytes)?;
            if snapshot.paths.contains(&path) || backed_up.paths.contains(&path) {
                continue;
            }
            let Ok(absolute) = checked_path(root, &path) else {
                // Unsafe paths are never deletion candidates in practice.
                continue;
            };
            match std::fs::symlink_metadata(&absolute) {
                Ok(metadata) if !metadata.is_dir() => {
                    extra.extend_from_slice(bytes);
                    extra.push(0);
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("reading {}", absolute.display()));
                }
            }
        }
        if !extra.is_empty() {
            stage_listed(root, git_dir, &index, &extra).await?;
            let commit = commit_tree(root, git_dir, &index, "wu restore recovery").await?;
            ensure_same_checkout(root, checkpoint).await?;
            // Keep the manifest stable; this ref is advanced before removal.
            run(
                root,
                git_dir,
                &index,
                &["update-ref", &self.reference, &commit],
            )
            .await?;
        }
        Ok(())
    }

    async fn discard(self, operation: &Operation, root: &Path) {
        // Remove metadata first. A crash between these steps leaves an extra
        // ref, not a manifest pointing at an object Git may collect.
        if let Err(error) = std::fs::remove_file(&self.manifest) {
            log::warn!(
                "could not remove recovery manifest {}: {error}",
                self.manifest.display()
            );
            return;
        }
        if let Err(error) = run(
            root,
            &operation.git_dir,
            &operation.index,
            &["update-ref", "-d", &self.reference],
        )
        .await
        {
            log::warn!(
                "could not remove recovery ref {}: {error:#}",
                self.reference
            );
        }
    }
}

fn remove_recovery_manifest(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            "could not remove recovery manifest {}: {error}",
            path.display()
        );
    }
}

async fn commit_tree(root: &Path, git_dir: &Path, index: &Path, message: &str) -> Result<String> {
    let tree = run(root, git_dir, index, &["write-tree"]).await?;
    let commit = run(
        root,
        git_dir,
        index,
        &["commit-tree", tree.trim(), "-m", message],
    )
    .await?;
    Ok(commit.trim().to_string())
}

/// Returns the worktree that contains `start`, if there is one.
pub fn find_worktree_root(start: &Path) -> Option<PathBuf> {
    let find = |path: &Path| {
        path.ancestors()
            .find(|ancestor| matches!(ancestor.join(".git").try_exists(), Ok(true)))
            .map(Path::to_path_buf)
    };
    find(start).or_else(|| {
        std::fs::canonicalize(start)
            .ok()
            .and_then(|path| find(&path))
    })
}

/// Only a session whose checkpoint metadata was saved may drop older refs.
pub async fn prune_saved(store: &Path, root: &Path, session_id: &str, oldest_turn: usize) {
    let operation = Operation::begin(store, root).await;
    let git_dir = &operation.git_dir;
    let index = &operation.index;
    let prefix = format!("refs/checkpoints/{session_id}/");
    let refs = match run(
        root,
        git_dir,
        index,
        &["for-each-ref", "--format=%(refname)", &prefix],
    )
    .await
    {
        Ok(refs) => refs,
        Err(error) => {
            log::info!("could not list checkpoint refs: {error:#}");
            return;
        }
    };

    let mut dropped_any = false;
    for reference in refs.lines() {
        // Old versions used a mutable ref named by turn. New captures use
        // immutable turn-commit refs so an unsaved capture of the same turn
        // cannot invalidate metadata already persisted on disk.
        let Some(turn) = reference
            .strip_prefix(&prefix)
            .and_then(|name| name.split('-').next())
            .and_then(|turn| turn.parse::<usize>().ok())
        else {
            continue;
        };
        if turn >= oldest_turn {
            continue;
        }
        match run(root, git_dir, index, &["update-ref", "-d", reference]).await {
            Ok(_) => dropped_any = true,
            Err(error) => log::info!("could not drop checkpoint {reference}: {error:#}"),
        }
    }
    if dropped_any
        && let Err(error) = run(root, git_dir, index, &["gc", "--quiet", "--prune=now"]).await
    {
        log::info!("could not drop pruned checkpoints: {error:#}");
    }
}

fn checkpoint_ref(session_id: &str, turn: usize, commit: &str) -> String {
    format!("refs/checkpoints/{session_id}/{turn}-{commit}")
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

    fn recovery_index(&self) -> PathBuf {
        self.index.with_extension("recovery-index")
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        for path in [
            &self.index,
            &self.recovery_index(),
            &self.index.with_extension("paths"),
        ] {
            if let Err(error) = std::fs::remove_file(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::debug!("could not remove {}: {error}", path.display());
            }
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
    let resolved = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    find_worktree_root(&resolved).unwrap_or(resolved)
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
#[derive(Clone)]
pub struct RunLease {
    _guard: Arc<RunLeaseGuard>,
}

struct RunLeaseGuard {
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
            _guard: Arc::new(RunLeaseGuard {
                _lease: lease,
                running: gate.running.clone(),
            }),
        }
    }
}

impl Drop for RunLeaseGuard {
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
    let output = run_project_bytes(root, &["rev-parse", "--absolute-git-dir"]).await?;
    // Git emits a newline terminator, not a whitespace-delimited path.
    let output = output.strip_suffix(b"\n").unwrap_or(&output);
    #[cfg(windows)]
    let output = output.strip_suffix(b"\r").unwrap_or(output);
    let git_dir = git_path(output)?;
    let git_dir = std::fs::canonicalize(&git_dir)
        .with_context(|| format!("resolving {}", git_dir.display()))?;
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
    if created.is_none() && token.is_none() {
        bail!("could not identify checkout at {}", git_dir.display());
    }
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
        Ok(text) => uuid::Uuid::parse_str(&text)
            .ok()
            .map(|token| token.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && record => {
            let token = uuid::Uuid::new_v4().to_string();
            let temporary = git_dir.join(format!("{CHECKOUT_TOKEN_FILE}.{token}.tmp"));
            let result = (|| -> std::io::Result<()> {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)?;
                std::io::Write::write_all(&mut file, token.as_bytes())?;
                file.sync_all()?;
                drop(file);
                // Link only if the name is absent. A concurrent writer must
                // never see a partial marker or have its valid token replaced.
                std::fs::hard_link(&temporary, &path)
            })();
            if let Err(error) = std::fs::remove_file(&temporary)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::debug!("could not remove {}: {error}", temporary.display());
            }
            match result {
                Ok(()) => Some(token),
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
    let expected = checkpoint
        .checkout
        .as_ref()
        .context("the checkpoint predates checkout verification and cannot be restored safely")?;
    verify_checkout(root, expected).await
}

async fn verify_checkout(root: &Path, expected: &CheckoutId) -> Result<()> {
    let current = checkout_id(root, false).await.with_context(|| {
        format!(
            "could not verify the checkpoint belongs to this checkout, so {} is left alone",
            root.display()
        )
    })?;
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
            // A path alone is not proof that the checkout is still the same.
            _ => false,
        },
    }
}

/// The actual repository is the authority for both tracked paths and ignore
/// rules, including its local excludes configuration. The shadow repository
/// must not apply a different set of rules.
async fn worktree_inventory(worktree: &Path) -> Result<Vec<u8>> {
    run_project_bytes(
        worktree,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )
    .await
}

async fn stage_worktree(worktree: &Path, git_dir: &Path, index: &Path) -> Result<()> {
    let listed = worktree_inventory(worktree).await?;
    stage_listed(worktree, git_dir, index, &listed).await
}

async fn stage_listed(worktree: &Path, git_dir: &Path, index: &Path, listed: &[u8]) -> Result<()> {
    let mut paths = Vec::new();
    for bytes in git_paths(listed) {
        let path = git_path(bytes)?;
        let absolute = safe_join(worktree, &path)
            .with_context(|| format!("path leaves the worktree: {}", path.display()))?;
        match std::fs::symlink_metadata(&absolute) {
            // A tracked file may now be a directory. git add on the directory
            // would recursively stage ignored descendants; its actual files
            // already appear separately in the inventory. Nested repos are
            // the one directory entry Git stores as a gitlink.
            Ok(metadata) if metadata.is_dir() && !absolute.join(".git").exists() => {}
            Ok(_) => {
                paths.extend_from_slice(bytes);
                paths.push(0);
            }
            // The project's index also lists tracked files deleted from the
            // worktree; those must not appear in the captured tree.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", absolute.display()));
            }
        }
    }
    if paths.is_empty() {
        // write-tree requires an index, even for an empty worktree.
        if !index.is_file() {
            run(worktree, git_dir, index, &["read-tree", "--empty"]).await?;
        }
        return Ok(());
    }

    // Git's literal, NUL-delimited pathspec input avoids shell expansion,
    // encoding loss, and the operating system's command-line length limit.
    let pathspec = index.with_extension("paths");
    std::fs::write(&pathspec, paths)?;
    let mut command = shadow_command(worktree, git_dir, index);
    command
        .args(["--literal-pathspecs", "add", "-f", "--pathspec-file-nul"])
        .arg("--pathspec-from-file")
        .arg(&pathspec);
    finish(&mut command, &["add", "-f"]).await.map(|_| ())
}

/// Runs git against the shadow repository, with the project as its worktree.
async fn run(worktree: &Path, git_dir: &Path, index: &Path, args: &[&str]) -> Result<String> {
    let output = run_bytes(worktree, git_dir, index, args).await?;
    Ok(String::from_utf8(output)?)
}

async fn run_bytes(
    worktree: &Path,
    git_dir: &Path,
    index: &Path,
    args: &[&str],
) -> Result<Vec<u8>> {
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

async fn finish(command: &mut Command, args: &[&str]) -> Result<Vec<u8>> {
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
    Ok(output.stdout)
}

/// Runs git against the project's own repository, read only.
async fn run_project_bytes(worktree: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = new_command("git");
    clear_repository_environment(&mut command);
    command.args(args).current_dir(worktree);
    finish(&mut command, args).await
}

fn git_path(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(std::str::from_utf8(bytes)?))
    }
}

fn git_paths(listed: &[u8]) -> impl Iterator<Item = &[u8]> {
    listed
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
}

fn paths_from_git(listed: &[u8]) -> Result<Vec<PathBuf>> {
    git_paths(listed).map(git_path).collect()
}

/// Reject a path whose existing parents are symlinks, reparse points or
/// ordinary files, and stop if a parent's metadata cannot be read.
fn checked_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let absolute = safe_join(root, path)
        .with_context(|| format!("path leaves the worktree: {}", path.display()))?;
    let mut current = root.to_path_buf();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        if components.peek().is_none() {
            break;
        }
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                #[cfg(windows)]
                let is_reparse_point = {
                    use std::os::windows::fs::MetadataExt as _;
                    metadata.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let is_reparse_point = false;
                if !metadata.is_dir() || metadata.is_symlink() || is_reparse_point {
                    bail!("unsafe parent directory {}", current.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", current.display()));
            }
        }
    }
    Ok(absolute)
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
            .args([
                "-c",
                "user.name=tests",
                "-c",
                "user.email=tests@example.com",
            ])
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

        assert_eq!(
            written(project.path(), "tracked.txt").as_deref(),
            Some("edited before")
        );
        assert_eq!(
            written(project.path(), "untracked.txt").as_deref(),
            Some("kept")
        );
        assert_eq!(written(project.path(), "created.txt"), None);
        assert_eq!(report.restored, 2);
        assert_eq!(report.removed, 1);
        assert!(report.failed.is_empty());
        let git_dir = shadow_git_dir(store.path(), project.path());
        let directory = git_dir.parent().unwrap().join("recoveries");
        assert!(std::fs::read_dir(directory).unwrap().next().is_none());
        assert!(
            git_output(
                project.path(),
                &[
                    "--git-dir",
                    git_dir.to_str().unwrap(),
                    "for-each-ref",
                    "refs/checkpoint-recovery/"
                ]
            )
            .is_empty()
        );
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

        let mut restoring = Box::pin(restore(store.path(), &checkpoint));
        assert!(
            restoring.as_mut().now_or_never().is_none(),
            "the real restore must wait while the worktree lease is taken"
        );
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("after"),
            "a restore must not write while another chat holds the lease"
        );

        drop(lease);
        let report = restoring
            .await
            .expect("the restore finishes once the lease is free");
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
    async fn a_retained_run_can_transfer_its_lease_while_restore_waits(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let run = RunLease::acquire(directory.path()).await;
        let mut restoring = Box::pin(RestoreLease::acquire(directory.path()));
        assert!(restoring.as_mut().now_or_never().is_none());

        let next_turn = run.clone();
        drop(run);
        assert!(run_in_progress(directory.path()));
        assert!(restoring.as_mut().now_or_never().is_none());
        drop(next_turn);
        let _lease = restoring.await;
        assert!(!run_in_progress(directory.path()));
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
            !finishes_within(
                &mut restore.as_mut(),
                std::time::Duration::from_millis(1500)
            ),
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
    async fn a_checkpoint_from_another_checkout_is_not_restored(cx: &mut gpui::TestAppContext) {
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
        assert!(error.to_string().contains("checkout"), "{error:#}");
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
        assert!(error.to_string().contains("checkout"), "{error:#}");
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
        // A path without either identity proof cannot authorize a restore.
        assert!(!same_checkout(&id(None, None), &id(None, None)));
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
    async fn restore_rechecks_the_checkout_after_waiting_for_shadow_store(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();

        let operation = Operation::begin(store.path(), project.path()).await;
        let mut restoring = Box::pin(restore(store.path(), &checkpoint));
        assert!(restoring.as_mut().now_or_never().is_none());

        std::fs::remove_dir_all(project.path().join(".git")).unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "replacement checkout").unwrap();
        drop(operation);

        assert!(restoring.await.is_err());
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("replacement checkout")
        );
    }

    #[gpui::test]
    async fn subdirectory_chats_share_the_worktree_lease(cx: &mut gpui::TestAppContext) {
        let project = tempfile::tempdir().unwrap();
        init_repo(project.path());
        let subdirectory = project.path().join("subdirectory");
        std::fs::create_dir(&subdirectory).unwrap();
        let lease = RestoreLease::acquire(project.path()).await;
        assert!(restore_in_progress(&subdirectory));
        let mut run = Box::pin(RunLease::acquire(&subdirectory));
        assert!(run.as_mut().now_or_never().is_none());
        drop(lease);
        let _run = run.await;
        assert!(run_in_progress(project.path()));
        cx.executor().allow_parking();
    }

    #[gpui::test]
    async fn project_local_excludes_are_used_for_capture_and_restore(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".git/info/exclude"), "secret.txt\n").unwrap();
        std::fs::write(
            project.path().join(".git/local-excludes"),
            "private.txt\ntracked.txt\n",
        )
        .unwrap();
        git(
            project.path(),
            &["config", "core.excludesFile", ".git/local-excludes"],
        );
        for name in ["secret.txt", "private.txt", "tracked.txt"] {
            std::fs::write(project.path().join(name), "before").unwrap();
        }
        git(project.path(), &["add", "-f", "tracked.txt"]);

        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        for name in ["secret.txt", "private.txt", "tracked.txt"] {
            std::fs::write(project.path().join(name), "after").unwrap();
        }
        restore(store.path(), &checkpoint).await.unwrap();
        assert_eq!(
            written(project.path(), "secret.txt").as_deref(),
            Some("after")
        );
        assert_eq!(
            written(project.path(), "private.txt").as_deref(),
            Some("after")
        );
        assert_eq!(
            written(project.path(), "tracked.txt").as_deref(),
            Some("before")
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn native_path_bytes_and_trailing_space_in_git_dir_are_preserved(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::os::unix::ffi::OsStrExt as _;
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let metadata_parent = tempfile::tempdir().unwrap();
        let metadata = metadata_parent.path().join("metadata ");
        let store = tempfile::tempdir().unwrap();
        git(
            project.path(),
            &[
                "init",
                "--quiet",
                "--separate-git-dir",
                metadata.to_str().unwrap(),
            ],
        );
        let name = std::ffi::OsStr::from_bytes(b"draft-\xff.txt");
        std::fs::write(project.path().join(name), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        assert_eq!(
            checkpoint.checkout.as_ref().unwrap().git_dir,
            std::fs::canonicalize(metadata).unwrap()
        );
        std::fs::write(project.path().join(name), "after").unwrap();
        let new_name = std::ffi::OsStr::from_bytes(b"new-\xfe.txt");
        std::fs::write(project.path().join(new_name), "new").unwrap();
        restore(store.path(), &checkpoint).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(project.path().join(name)).unwrap(),
            "before"
        );
        assert!(!project.path().join(new_name).exists());
    }

    #[gpui::test]
    async fn an_unsaved_capture_does_not_overwrite_a_published_ref(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "saved").unwrap();
        let saved = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        std::fs::write(project.path().join("a.txt"), "unsaved").unwrap();
        capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        let git_dir = shadow_git_dir(store.path(), project.path());
        let refs = git_output(
            project.path(),
            &[
                "--git-dir",
                git_dir.to_str().unwrap(),
                "for-each-ref",
                "refs/checkpoints/session-a/",
            ],
        );
        assert_eq!(refs.lines().count(), 2);
        restore(store.path(), &saved).await.unwrap();
        assert_eq!(written(project.path(), "a.txt").as_deref(), Some("saved"));
    }

    #[gpui::test]
    async fn interrupted_restore_keeps_the_preimage_including_hidden_deletions(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".gitignore"), "keep.secret\n").unwrap();
        std::fs::write(project.path().join("before.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();

        std::fs::write(
            project.path().join(".gitignore"),
            "keep.secret\nbefore.txt\nnew.txt\n",
        )
        .unwrap();
        std::fs::write(project.path().join("before.txt"), "modified while ignored").unwrap();
        std::fs::write(project.path().join("new.txt"), "created while ignored").unwrap();
        std::fs::write(project.path().join("keep.secret"), "unrelated ignored data").unwrap();

        // Exercise the same guarded operations as restore, then simulate the
        // process stopping after mutation but before recovery cleanup.
        let operation = Operation::begin(store.path(), project.path()).await;
        let snapshot = tree_inventory(
            project.path(),
            &operation.git_dir,
            &operation.index,
            &checkpoint.commit,
        )
        .await
        .unwrap();
        let recovery = RecoveryPoint::create(&operation, &checkpoint, &snapshot)
            .await
            .unwrap();
        let report = restore_with_recovery(&operation, &checkpoint, &snapshot, &recovery)
            .await
            .unwrap();
        assert!(report.failed.is_empty());
        assert_eq!(written(project.path(), "new.txt"), None);
        let backed_up = tree_inventory(
            project.path(),
            &operation.git_dir,
            &operation.index,
            &recovery.reference,
        )
        .await
        .unwrap();
        assert!(backed_up.paths.contains(Path::new("new.txt")));
        assert!(!backed_up.paths.contains(Path::new("keep.secret")));
        let manifest = recovery.manifest.clone();
        drop(operation);
        drop(recovery);

        // The new process can load the durable manifest; it names both the
        // shadow ref and the checkout in which it is safe to recover.
        let saved: TurnCheckpoint =
            serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
        let report = restore(store.path(), &saved).await.unwrap();
        assert!(report.failed.is_empty());
        assert_eq!(
            written(project.path(), "before.txt").as_deref(),
            Some("modified while ignored")
        );
        assert_eq!(
            written(project.path(), "new.txt").as_deref(),
            Some("created while ignored")
        );
        assert_eq!(
            written(project.path(), "keep.secret").as_deref(),
            Some("unrelated ignored data")
        );
    }

    #[gpui::test]
    async fn partial_restore_retains_recovery_and_never_stages_unrelated_ignored_files(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join(".gitignore"), "*.secret\n").unwrap();
        std::fs::write(project.path().join("obsolete"), "tracked file").unwrap();
        git(project.path(), &["add", "obsolete", ".gitignore"]);
        git(project.path(), &["commit", "--quiet", "-m", "base"]);
        std::fs::remove_file(project.path().join("obsolete")).unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();

        std::fs::create_dir(project.path().join("obsolete")).unwrap();
        std::fs::write(project.path().join("obsolete/visible"), "new").unwrap();
        std::fs::write(project.path().join("obsolete/ignored.secret"), "private").unwrap();
        let report = restore(store.path(), &checkpoint).await.unwrap();
        assert!(
            report
                .failed
                .iter()
                .any(|(path, _)| path == Path::new("obsolete"))
        );
        assert_eq!(
            written(project.path(), "obsolete/ignored.secret").as_deref(),
            Some("private")
        );

        let git_dir = shadow_git_dir(store.path(), project.path());
        let directory = git_dir.parent().unwrap().join("recoveries");
        let mut manifests = std::fs::read_dir(directory).unwrap();
        let manifest = manifests.next().unwrap().unwrap().path();
        assert!(manifests.next().is_none());
        let saved: TurnCheckpoint =
            serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
        let tree = git_output(
            project.path(),
            &[
                "--git-dir",
                git_dir.to_str().unwrap(),
                "ls-tree",
                "-r",
                "--name-only",
                &saved.commit,
            ],
        );
        assert!(tree.contains("obsolete/visible"));
        assert!(!tree.contains("ignored.secret"));
    }

    #[gpui::test]
    async fn legacy_checkpoint_is_refused_before_writing(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::write(project.path().join("a.txt"), "before").unwrap();
        let mut checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        checkpoint.checkout = None;
        std::fs::write(project.path().join("a.txt"), "current work").unwrap();
        assert!(restore(store.path(), &checkpoint).await.is_err());
        assert_eq!(
            written(project.path(), "a.txt").as_deref(),
            Some("current work")
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn symlink_parent_is_refused_before_writing(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let project = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        init_repo(project.path());
        std::fs::create_dir(project.path().join("dir")).unwrap();
        std::fs::write(project.path().join("dir/a.txt"), "before").unwrap();
        let checkpoint = capture(store.path(), project.path(), "session-a", 0)
            .await
            .unwrap();
        std::fs::remove_dir_all(project.path().join("dir")).unwrap();
        std::fs::write(outside.path().join("a.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join("dir")).unwrap();
        assert!(restore(store.path(), &checkpoint).await.is_err());
        assert_eq!(written(outside.path(), "a.txt").as_deref(), Some("outside"));
        assert!(
            std::fs::symlink_metadata(project.path().join("dir"))
                .unwrap()
                .is_symlink()
        );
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
        let refs = || {
            git_output(
                project.path(),
                &[
                    "--git-dir",
                    git_dir.to_str().unwrap(),
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/checkpoints/session-a/",
                ],
            )
        };
        assert_eq!(refs().lines().count(), MAX_CHECKPOINTS + 3);
        prune_saved(store.path(), project.path(), "session-a", 3).await;
        let refs = refs();
        assert_eq!(refs.lines().count(), MAX_CHECKPOINTS);
        assert!(!refs.contains("/0-"));
        assert!(!refs.contains("/2-"));
        assert!(refs.contains("/12-"));
    }
}
