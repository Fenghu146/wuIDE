use anyhow::{Context as _, Result};
use client::Client;
use db::kvp::KeyValueStore;
use futures_lite::StreamExt;
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, Global, PromptButton,
    Task, TaskExt, Window, actions,
};
use http_client::{HttpClient, HttpClientWithUrl, HttpRequestExt, RedirectPolicy};
use i18n::t;
use paths::remote_servers_dir;
use release_channel::ReleaseChannel;
use semver::Version;
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, Settings, SettingsStore};
use sha2::{Digest, Sha256};
use smol::fs::File;
use smol::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};
use std::mem;
use std::{
    env::{
        self,
        consts::{ARCH, OS},
    },
    ffi::OsStr,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use util::command::new_command;
use workspace::Workspace;

mod update_manifest;

use update_manifest::{
    SignedUpdateManifest, UPDATE_MANIFEST_ASSET_NAME, signature_required, verify_manifest,
};

const SHOULD_SHOW_UPDATE_NOTIFICATION_KEY: &str = "auto-updater-should-show-updated-notification";
/// The version the user chose to skip. It stays quiet until a higher one ships.
const SKIPPED_VERSION_KEY: &str = "auto-updater-skipped-version";

#[derive(Debug)]
struct MissingDependencyError(String);

impl std::fmt::Display for MissingDependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for MissingDependencyError {}
const POLL_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
/// Release metadata is a small JSON document, so a request that has not answered
/// by then is riding a dead connection. Without a deadline the poll stays
/// pending forever and every later check is ignored until the app restarts.
const RELEASE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REMOTE_SERVER_CACHE_LIMIT: usize = 5;
/// A manifest is a small JSON document. Reading more than this would turn a
/// hostile release asset into an unbounded allocation before verification.
const MAX_UPDATE_MANIFEST_BYTES: usize = 64 * 1024;
/// Cross-process guard so that two running instances (for example with
/// different `--user-data-dir`s) never download or install an update at the
/// same time. The OS releases the lock when the process exits, however it exits.
struct UpdateLock {
    _file: std::fs::File,
}

impl UpdateLock {
    fn path() -> PathBuf {
        #[cfg(test)]
        let file_name = format!("wu-auto-update-{}.lock", std::process::id());
        #[cfg(not(test))]
        let file_name = "wu-auto-update.lock".to_string();
        paths::temp_dir().join(file_name)
    }

    fn try_acquire() -> Result<Self> {
        let path = Self::path();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening update lock at {path:?}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("another Wu instance is already checking for updates")
            }
            Err(std::fs::TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("locking update lock at {path:?}"))
            }
        }
    }
}

fn verify_digest(hasher: Sha256, expected_digest: Option<&str>, url: &str) -> Result<()> {
    let Some(expected_digest) = expected_digest else {
        log::warn!("no digest published for {url}, skipping download verification");
        return Ok(());
    };
    let actual_digest = format!("{:x}", hasher.finalize());
    anyhow::ensure!(
        actual_digest.eq_ignore_ascii_case(expected_digest),
        "download from {url} failed SHA-256 verification: expected {expected_digest}, got {actual_digest}"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_rsync_install_hint() -> &'static str {
    let os_release = match std::fs::read_to_string("/etc/os-release") {
        Ok(os_release) => os_release,
        Err(_) => return i18n::n!("Please install rsync using your package manager"),
    };

    let mut distribution_ids = Vec::new();
    for line in os_release.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("ID=") {
            distribution_ids.push(value.trim_matches('"').to_ascii_lowercase());
        } else if let Some(value) = trimmed.strip_prefix("ID_LIKE=") {
            for id in value.trim_matches('"').split_whitespace() {
                distribution_ids.push(id.to_ascii_lowercase());
            }
        }
    }

    let package_manager_hint = if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "arch")
    {
        Some(i18n::n!("Install it with: sudo pacman -S rsync"))
    } else if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "debian" || distribution_id == "ubuntu")
    {
        Some(i18n::n!("Install it with: sudo apt install rsync"))
    } else if distribution_ids.iter().any(|distribution_id| {
        distribution_id == "fedora"
            || distribution_id == "rhel"
            || distribution_id == "centos"
            || distribution_id == "rocky"
            || distribution_id == "almalinux"
    }) {
        Some(i18n::n!("Install it with: sudo dnf install rsync"))
    } else if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "nixos")
    {
        Some(i18n::n!("Install pkgs.rsync from nixpkgs"))
    } else {
        None
    };

    package_manager_hint.unwrap_or(i18n::n!("Please install rsync using your package manager"))
}

actions!(
    auto_update,
    [
        /// Checks for available updates.
        Check,
        /// Dismisses the update error message.
        DismissMessage,
        /// Opens the release notes for the current version in a browser.
        ViewReleaseNotes,
    ]
);

#[derive(Clone, Debug)]
pub enum AutoUpdateStatus {
    Idle,
    Checking,
    /// A newer release exists and is waiting for the user to approve the
    /// download, so that installing always stays an explicit decision.
    Available {
        version: Version,
        digest: Option<String>,
        release_url: Option<String>,
    },
    Downloading {
        version: Version,
        /// Download progress as a fraction in the range `0.0..=1.0`, or `None`
        /// when the total download size is not yet known.
        progress: Option<f32>,
    },
    Installing {
        version: Version,
    },
    Updated {
        version: Version,
    },
    Errored {
        error: Arc<anyhow::Error>,
    },
}

impl PartialEq for AutoUpdateStatus {
    // `progress` is deliberately not compared: two `Downloading` statuses for
    // the same version are equal regardless of how far the download is.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (AutoUpdateStatus::Idle, AutoUpdateStatus::Idle) => true,
            (AutoUpdateStatus::Checking, AutoUpdateStatus::Checking) => true,
            (
                AutoUpdateStatus::Available {
                    version: v1,
                    digest: digest1,
                    release_url: url1,
                },
                AutoUpdateStatus::Available {
                    version: v2,
                    digest: digest2,
                    release_url: url2,
                },
            ) => v1 == v2 && digest1 == digest2 && url1 == url2,
            (
                AutoUpdateStatus::Downloading { version: v1, .. },
                AutoUpdateStatus::Downloading { version: v2, .. },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Installing { version: v1 },
                AutoUpdateStatus::Installing { version: v2 },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Updated { version: v1 },
                AutoUpdateStatus::Updated { version: v2 },
            ) => v1 == v2,
            (AutoUpdateStatus::Errored { error: e1 }, AutoUpdateStatus::Errored { error: e2 }) => {
                e1.to_string() == e2.to_string()
            }
            _ => false,
        }
    }
}

impl AutoUpdateStatus {
    pub fn is_updated(&self) -> bool {
        matches!(self, Self::Updated { .. })
    }
}

pub struct AutoUpdater {
    status: AutoUpdateStatus,
    current_version: Version,
    client: Arc<Client>,
    pending_poll: Option<Task<Option<()>>>,
    quit_subscription: Option<gpui::Subscription>,
    update_check_type: UpdateCheckType,
    _wake_subscription: gpui::Subscription,
    dismissed_status: Option<AutoUpdateStatus>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ReleaseAsset {
    pub version: String,
    pub url: String,
    /// Hex SHA-256 of the asset, when the release publishes one.
    pub digest: Option<String>,
}

const GITHUB_RELEASES_API_URL: &str = "https://api.github.com/repos/Fenghu146/wuIDE/releases";
/// The remote server is published in a release of its own. Its tag is this
/// prefix in front of the tag of the IDE release, so it does not start with a
/// "v" and publishing it does not start another run of the release workflow,
/// which triggers on "v*" tags.
const REMOTE_SERVER_TAG_PREFIX: &str = "remote-server-";

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn github_asset_name(asset: &str, os: &str, arch: &str) -> Result<String> {
    match (asset, os) {
        ("zed", "macos") => Ok(format!("IDE-{arch}.dmg")),
        ("zed", "linux") => Ok(format!("ide-linux-{arch}.tar.gz")),
        ("zed", "windows") => Ok(format!("IDE-{arch}.exe")),
        ("wu-remote-server", _) => Ok(format!("wu-remote-server-{os}-{arch}.gz")),
        _ => anyhow::bail!("no release asset for {asset} on {os}"),
    }
}

/// Turn a release digest into the bare hex string used by `verify_digest`.
/// An empty digest must become `None`, otherwise verification receives
/// `Some("")` and treats it as a real checksum.
fn normalize_release_digest(digest: Option<String>) -> Option<String> {
    digest.filter(|digest| !digest.is_empty()).map(|digest| {
        digest
            .strip_prefix("sha256:")
            .map(str::to_owned)
            .unwrap_or(digest)
    })
}

async fn fetch_signed_update_manifest(
    url: &str,
    http_client: &HttpClientWithUrl,
) -> Result<SignedUpdateManifest> {
    let mut response = http_client.get(url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to fetch update manifest: {:?}",
        response.status()
    );

    let mut body = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let bytes_read = response.body_mut().read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..bytes_read]);
        anyhow::ensure!(
            body.len() <= MAX_UPDATE_MANIFEST_BYTES,
            "update manifest exceeds the {MAX_UPDATE_MANIFEST_BYTES} byte limit"
        );
    }
    SignedUpdateManifest::parse(&body)
}

fn announcement_metadata(release: &GitHubRelease) -> (Option<String>, Option<String>) {
    let digest = match github_asset_name("zed", OS, ARCH) {
        Ok(asset_name) => release
            .assets
            .iter()
            .find(|asset| asset.name == asset_name)
            .and_then(|asset| asset.digest.clone())
            .and_then(|digest| normalize_release_digest(Some(digest)))
            .map(|digest| format!("sha256:{digest}")),
        Err(error) => {
            log::warn!("Auto Update: cannot name the asset for digest display: {error}");
            None
        }
    };
    let release_url = (!release.html_url.is_empty()).then(|| release.html_url.clone());
    (digest, release_url)
}

struct MacOsUnmounter<'a> {
    mount_path: PathBuf,
    background_executor: &'a BackgroundExecutor,
}

impl MacOsUnmounter<'_> {
    /// Unmounts the disk image and waits for completion. This must happen
    /// before the `InstallerDir` is dropped: deleting the temp dir while the
    /// image is still mounted inside it fails silently and leaks the
    /// directory (and the downloaded DMG) in the system temp dir.
    async fn unmount(mut self) {
        let mount_path = mem::take(&mut self.mount_path);
        unmount_disk_image(&mount_path).await;
    }
}

impl Drop for MacOsUnmounter<'_> {
    fn drop(&mut self) {
        let mount_path = mem::take(&mut self.mount_path);
        // Safety net for early exits and cancellation; the happy path calls
        // `unmount`, which leaves the path empty.
        if mount_path.as_os_str().is_empty() {
            return;
        }
        self.background_executor
            .spawn(async move { unmount_disk_image(&mount_path).await })
            .detach();
    }
}

async fn unmount_disk_image(mount_path: &Path) {
    let unmount_output = new_command("hdiutil")
        .args(["detach", "-force"])
        .arg(mount_path)
        .output()
        .await;
    match unmount_output {
        Ok(output) if output.status.success() => {
            log::info!("Successfully unmounted the disk image");
        }
        Ok(output) => {
            log::error!(
                "Failed to unmount disk image: {:?}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Err(error) => {
            log::error!("Error while trying to unmount disk image: {:?}", error);
        }
    }
}

#[derive(Clone, Copy, Debug, RegisterSetting)]
struct AutoUpdateSetting(bool);

/// Whether or not to automatically check for updates.
///
/// Default: true
impl Settings for AutoUpdateSetting {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self(content.auto_update.unwrap())
    }
}

#[derive(Default)]
struct GlobalAutoUpdate(Option<Entity<AutoUpdater>>);

impl Global for GlobalAutoUpdate {}

pub fn init(client: Arc<Client>, cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|_, action, window, cx| check(action, window, cx));

        workspace.register_action(|_, action, _, cx| {
            view_release_notes(action, cx);
        });
    })
    .detach();

    let version = release_channel::AppVersion::global(cx);
    let auto_updater = cx.new(|cx| {
        let updater = AutoUpdater::new(version, client, cx);

        let poll_for_updates = ReleaseChannel::try_global(cx)
            .map(|channel| channel.poll_for_updates())
            .unwrap_or(false);

        if option_env!("ZED_UPDATE_EXPLANATION").is_none()
            && env::var("ZED_UPDATE_EXPLANATION").is_err()
            && poll_for_updates
        {
            let mut update_subscription = AutoUpdateSetting::get_global(cx)
                .0
                .then(|| updater.start_polling(cx));

            cx.observe_global::<SettingsStore>(move |updater: &mut AutoUpdater, cx| {
                if AutoUpdateSetting::get_global(cx).0 {
                    if update_subscription.is_none() {
                        update_subscription = Some(updater.start_polling(cx))
                    }
                } else {
                    update_subscription.take();
                }
            })
            .detach();
        }

        updater
    });
    cx.set_global(GlobalAutoUpdate(Some(auto_updater)));
}

pub fn check(_: &Check, window: &mut Window, cx: &mut App) {
    if let Some(message) = option_env!("ZED_UPDATE_EXPLANATION")
        .map(ToOwned::to_owned)
        .or_else(|| env::var("ZED_UPDATE_EXPLANATION").ok())
    {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            &t!("WuIDE was installed via a package manager."),
            Some(&message),
            &[PromptButton::ok(t!("OK"))],
            cx,
        ));
        return;
    }

    if !ReleaseChannel::try_global(cx)
        .map(|channel| channel.poll_for_updates())
        .unwrap_or(false)
    {
        return;
    }

    if let Some(updater) = AutoUpdater::get(cx) {
        updater.update(cx, |updater, cx| updater.poll(UpdateCheckType::Manual, cx));
    } else {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            &t!("Could not check for updates"),
            Some(&t!("Auto-updates disabled for non-bundled app.")),
            &[PromptButton::ok(t!("OK"))],
            cx,
        ));
    }
}

pub fn release_notes_url(cx: &mut App) -> Option<String> {
    let release_channel = ReleaseChannel::try_global(cx)?;
    let url = match release_channel {
        ReleaseChannel::Stable => {
            let auto_updater = AutoUpdater::get(cx)?;
            let auto_updater = auto_updater.read(cx);
            let mut current_version = auto_updater.current_version.clone();
            current_version.pre = semver::Prerelease::EMPTY;
            current_version.build = semver::BuildMetadata::EMPTY;
            format!("https://github.com/Fenghu146/wuIDE/releases/tag/v{current_version}")
        }
        ReleaseChannel::Dev => "https://github.com/Fenghu146/wuIDE/commits/main/".to_string(),
    };
    Some(url)
}

pub fn digest_preview(digest: &str) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    let mut remaining = hex.chars();
    let prefix: String = remaining.by_ref().take(12).collect();
    if remaining.next().is_some() {
        format!("sha256:{prefix}…")
    } else {
        format!("sha256:{prefix}")
    }
}

pub fn view_release_notes(_: &ViewReleaseNotes, cx: &mut App) -> Option<()> {
    let url = release_notes_url(cx)?;
    cx.open_url(&url);
    None
}

#[cfg(not(target_os = "windows"))]
const INSTALLER_DIR_PREFIX: &str = "wu-auto-update";

#[cfg(not(target_os = "windows"))]
struct InstallerDir(tempfile::TempDir);

#[cfg(not(target_os = "windows"))]
impl InstallerDir {
    async fn new() -> Result<Self> {
        Ok(Self(
            tempfile::Builder::new()
                .prefix(INSTALLER_DIR_PREFIX)
                .tempdir()?,
        ))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

#[cfg(target_os = "windows")]
struct InstallerDir(PathBuf);

#[cfg(target_os = "windows")]
impl InstallerDir {
    async fn new() -> Result<Self> {
        let installer_dir = std::env::current_exe()?
            .parent()
            .context("No parent dir for IDE.exe")?
            .join("updates");
        if smol::fs::metadata(&installer_dir).await.is_ok() {
            smol::fs::remove_dir_all(&installer_dir).await?;
        }
        smol::fs::create_dir(&installer_dir).await?;
        Ok(Self(installer_dir))
    }

    fn path(&self) -> &Path {
        self.0.as_path()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UpdateCheckType {
    Automatic,
    Manual,
}

impl UpdateCheckType {
    pub fn is_manual(self) -> bool {
        self == Self::Manual
    }
}

impl AutoUpdater {
    pub fn get(cx: &mut App) -> Option<Entity<Self>> {
        cx.default_global::<GlobalAutoUpdate>().0.clone()
    }

    fn new(current_version: Version, client: Arc<Client>, cx: &mut Context<Self>) -> Self {
        // On windows, executable files cannot be overwritten while they are
        // running, so we must wait to overwrite the application until quitting
        // or restarting. When quitting the app, we spawn the auto update helper
        // to finish the auto update process after Zed exits. When restarting
        // the app after an update, we use `set_restart_path` to run the auto
        // update helper instead of the app, so that it can overwrite the app
        // and then spawn the new binary.
        #[cfg(target_os = "windows")]
        let quit_subscription = Some(cx.on_app_quit(|_, _| finalize_auto_update_on_quit()));
        #[cfg(not(target_os = "windows"))]
        let quit_subscription = None;

        cx.on_app_restart(|this, _| {
            this.quit_subscription.take();
        })
        .detach();

        // A download or check that was in flight when the machine went to sleep
        // is almost certainly riding a TCP connection that silently died during
        // suspend, so it would otherwise appear to stall indefinitely.
        let wake_subscription = cx.on_system_wake({
            let this = cx.entity().downgrade();
            move |cx| {
                this.update(cx, |this, cx| this.restart_after_wake(cx)).ok();
            }
        });

        Self {
            status: AutoUpdateStatus::Idle,
            current_version,
            client,
            pending_poll: None,
            quit_subscription,
            update_check_type: UpdateCheckType::Automatic,
            _wake_subscription: wake_subscription,
            dismissed_status: None,
        }
    }

    fn restart_after_wake(&mut self, cx: &mut Context<Self>) {
        // Only network phases can be safely restarted. `Installing` is a local
        // operation (mounting a dmg, rsync, etc.) that must not be interrupted.
        if !matches!(
            self.status,
            AutoUpdateStatus::Checking | AutoUpdateStatus::Downloading { .. }
        ) {
            return;
        }

        let check_type = self.update_check_type;
        self.pending_poll.take();
        self.status = AutoUpdateStatus::Idle;
        self.poll(check_type, cx);
    }

    pub fn start_polling(&self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let poll_interval = POLL_INTERVAL;

        cx.spawn(async move |this, cx| {
            if cfg!(target_os = "windows") {
                use util::ResultExt;

                cleanup_windows()
                    .await
                    .context("failed to cleanup old directories")
                    .log_err();
            }

            #[cfg(all(not(target_os = "windows"), not(test)))]
            cx.background_spawn(cleanup_stale_installer_dirs()).detach();

            loop {
                this.update(cx, |this, cx| this.poll(UpdateCheckType::Automatic, cx))?;
                cx.background_executor().timer(poll_interval).await;
            }
        })
    }

    pub fn update_check_type(&self) -> UpdateCheckType {
        self.update_check_type
    }

    pub fn poll(&mut self, check_type: UpdateCheckType, cx: &mut Context<Self>) {
        if check_type.is_manual() {
            self.dismissed_status = None;
        }
        if self.pending_poll.is_some() {
            if self.update_check_type == UpdateCheckType::Automatic {
                self.update_check_type = check_type;
                cx.notify();
            }
            return;
        }
        self.update_check_type = check_type;

        cx.notify();

        self.pending_poll = Some(cx.spawn(async move |this, cx| {
            let result = Self::update(this.upgrade()?, check_type, cx).await;
            this.update(cx, |this, cx| {
                this.pending_poll = None;
                if let Err(error) = result {
                    let is_missing_dependency =
                        error.downcast_ref::<MissingDependencyError>().is_some();
                    this.status = match check_type {
                        UpdateCheckType::Automatic if is_missing_dependency => {
                            log::warn!("auto-update: {}", error);
                            AutoUpdateStatus::Errored {
                                error: Arc::new(error),
                            }
                        }
                        // Be quiet if the check was automated (e.g. when offline)
                        UpdateCheckType::Automatic => {
                            log::info!("auto-update check failed: error:{:?}", error);
                            AutoUpdateStatus::Idle
                        }
                        UpdateCheckType::Manual => {
                            log::error!("auto-update failed: error:{:?}", error);
                            AutoUpdateStatus::Errored {
                                error: Arc::new(error),
                            }
                        }
                    };

                    cx.notify();
                }
            })
            .ok()
        }));
    }

    /// Starts the download and install of the release announced by
    /// [`AutoUpdateStatus::Available`]. The release metadata is fetched again so
    /// that the download url and digest are fresh.
    pub fn install_available_update(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.status, AutoUpdateStatus::Available { .. }) {
            return;
        }
        self.poll(UpdateCheckType::Manual, cx);
    }

    /// Records `version` as skipped, so automatic checks stay quiet until a
    /// higher release shows up.
    pub fn skip_version(&mut self, version: &Version, cx: &mut Context<Self>) -> Task<Result<()>> {
        if matches!(&self.status, AutoUpdateStatus::Available { version: available, .. } if available == version)
        {
            self.status = AutoUpdateStatus::Idle;
            cx.notify();
        }

        let kvp = KeyValueStore::global(cx);
        let version = version.to_string();
        cx.background_spawn(async move {
            kvp.write_kvp(SKIPPED_VERSION_KEY.to_string(), version)
                .await
        })
    }

    async fn is_version_skipped(version: &Version, cx: &mut AsyncApp) -> bool {
        let kvp = cx.update(|cx| KeyValueStore::global(cx));
        match cx
            .background_spawn(async move { kvp.read_kvp(SKIPPED_VERSION_KEY) })
            .await
        {
            Ok(skipped) => Self::skipped_record_covers(skipped.as_deref(), version),
            Err(error) => {
                log::warn!("auto-update: could not read the skipped version: {error:#}");
                false
            }
        }
    }

    fn skipped_record_covers(skipped: Option<&str>, candidate: &Version) -> bool {
        let Some(skipped) = skipped else {
            return false;
        };
        let Ok(skipped) = skipped.parse::<Version>() else {
            log::warn!("auto-update: ignoring unparsable skipped version {skipped:?}");
            return false;
        };
        skipped >= *candidate
    }

    pub fn current_version(&self) -> Version {
        self.current_version.clone()
    }

    pub fn status(&self) -> AutoUpdateStatus {
        self.status.clone()
    }

    pub fn dismissed_status(&self) -> Option<AutoUpdateStatus> {
        self.dismissed_status.clone()
    }

    pub fn dismiss_status(&mut self, status: AutoUpdateStatus, cx: &mut Context<Self>) {
        self.dismissed_status = Some(status);
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if let AutoUpdateStatus::Idle = self.status {
            return false;
        }
        self.status = AutoUpdateStatus::Idle;
        cx.notify();
        true
    }

    // If you are packaging Zed and need to override the place it downloads SSH remotes from,
    // you can override this function. You should also update get_remote_server_release_url to return
    // Ok(None).
    pub async fn download_remote_server_release(
        release_channel: ReleaseChannel,
        version: Option<Version>,
        os: &str,
        arch: &str,
        set_status: impl Fn(&str, &mut AsyncApp) + Send + 'static,
        cx: &mut AsyncApp,
    ) -> Result<PathBuf> {
        let this = cx.update(|cx| {
            cx.default_global::<GlobalAutoUpdate>()
                .0
                .clone()
                .context("auto-update not initialized")
        })?;

        set_status(&t!("Fetching remote server release"), cx);
        let release = Self::get_release_asset(
            &this,
            release_channel,
            version,
            "wu-remote-server",
            os,
            arch,
            cx,
        )
        .await?;

        let servers_dir = paths::remote_servers_dir();
        let channel_dir = servers_dir.join(release_channel.dev_name());
        let platform_dir = channel_dir.join(format!("{}-{}", os, arch));
        let version_path = platform_dir.join(format!("{}.gz", release.version));
        smol::fs::create_dir_all(&platform_dir).await.ok();

        let client = this.read_with(cx, |this, _| this.client.http_client());

        let mut needs_download = smol::fs::metadata(&version_path).await.is_err();
        if !needs_download
            && let Some(digest) = release.digest.as_deref()
            && let Err(error) = verify_cached_remote_server(&version_path, digest).await
        {
            log::warn!("Cached remote server archive failed verification: {error:#}");
            needs_download = true;
        }
        if needs_download {
            log::info!(
                "downloading wu-remote-server {os} {arch} version {}",
                release.version
            );
            set_status(&t!("Downloading remote server"), cx);
            download_remote_server_binary(&version_path, release, client).await?;
        }

        if let Err(error) =
            cleanup_remote_server_cache(&platform_dir, &version_path, REMOTE_SERVER_CACHE_LIMIT)
                .await
        {
            log::warn!(
                "Failed to clean up remote server cache in {:?}: {error:#}",
                platform_dir
            );
        }

        Ok(version_path)
    }

    pub async fn get_remote_server_release_url(
        channel: ReleaseChannel,
        version: Option<Version>,
        os: &str,
        arch: &str,
        cx: &mut AsyncApp,
    ) -> Result<Option<String>> {
        // The SSH direct-download path only accepts a URL, not an expected
        // digest. Trust-root builds must download locally, verify the signed
        // digest, and transfer those exact bytes over SSH.
        if signature_required() {
            return Ok(None);
        }
        let this = cx.update(|cx| {
            cx.default_global::<GlobalAutoUpdate>()
                .0
                .clone()
                .context("auto-update not initialized")
        })?;

        let release =
            Self::get_release_asset(&this, channel, version, "wu-remote-server", os, arch, cx)
                .await?;

        Ok(Some(release.url))
    }

    async fn get_release_asset(
        this: &Entity<Self>,
        _release_channel: ReleaseChannel,
        version: Option<Version>,
        asset: &str,
        os: &str,
        arch: &str,
        cx: &mut AsyncApp,
    ) -> Result<ReleaseAsset> {
        let http_client = this.read_with(cx, |this, _| this.client.http_client());

        // The remote server is published in a release of its own. The releases
        // before that carry the server binary in the IDE release, so the IDE
        // release stays the fallback.
        if asset == "wu-remote-server" {
            let (releases, failures) = Self::remote_server_releases(this, version, cx).await;
            let result =
                Self::find_release_asset(&releases, asset, os, arch, http_client.as_ref()).await;
            return if failures.is_empty() {
                result
            } else {
                result.with_context(|| {
                    t!(
                        "Failed to fetch release metadata: {failures}",
                        failures = failures.join("; ")
                    )
                })
            };
        }

        let release = Self::fetch_release(this, version, cx).await?;
        Self::verified_release_asset(&release, asset, os, arch, http_client.as_ref()).await
    }

    /// The releases that may carry the remote server asset, best first.
    ///
    /// The remote server lives in a release of its own since v1.6.0, named
    /// after the IDE release it belongs to. A client that knows its version
    /// names that release directly; a client that does not takes the version
    /// of the IDE release it uses, so both find the same pair. The IDE release
    /// itself is the last candidate: every release before the split carries
    /// the remote server in it.
    async fn remote_server_releases(
        this: &Entity<Self>,
        version: Option<Version>,
        cx: &mut AsyncApp,
    ) -> (Vec<GitHubRelease>, Vec<String>) {
        let mut releases = Vec::new();
        let mut failures = Vec::new();

        let ide_release = match Self::fetch_release(this, version.clone(), cx).await {
            Ok(release) => Some(release),
            Err(error) => {
                log::warn!("Could not read the IDE release: {error:#}");
                let ide_tag = version
                    .as_ref()
                    .map(|version| format!("v{version}"))
                    .unwrap_or_else(|| "latest".to_string());
                failures.push(format!("{ide_tag}: {error:#}"));
                None
            }
        };

        for tag in Self::remote_server_release_tags(
            version.as_ref(),
            ide_release
                .as_ref()
                .map(|release| release.tag_name.as_str()),
        ) {
            match Self::fetch_release_by_tag(this, &tag, cx).await {
                Ok(release) => releases.push(release),
                Err(error) => {
                    log::warn!("Could not read the remote server release {tag}: {error:#}");
                    failures.push(format!("{tag}: {error:#}"));
                }
            }
        }

        if let Some(release) = ide_release {
            releases.push(release);
        }

        (releases, failures)
    }

    /// The tags of the releases that may carry the remote server asset.
    fn remote_server_release_tags(
        version: Option<&Version>,
        ide_release_tag: Option<&str>,
    ) -> Vec<String> {
        let dedicated_tag = match version {
            Some(version) => {
                let mut version = version.clone();
                version.pre = semver::Prerelease::EMPTY;
                version.build = semver::BuildMetadata::EMPTY;
                Some(format!("{REMOTE_SERVER_TAG_PREFIX}v{version}"))
            }
            // Without a version, the tag of the IDE release names the release
            // of the remote server.
            None => ide_release_tag.map(|tag| format!("{REMOTE_SERVER_TAG_PREFIX}{tag}")),
        };
        dedicated_tag.into_iter().collect()
    }

    /// The asset of the first release that carries it. The error names the
    /// releases that were searched, because a client that cannot find the
    /// remote server has to tell the user where it looked.
    async fn find_release_asset(
        releases: &[GitHubRelease],
        asset: &str,
        os: &str,
        arch: &str,
        http_client: &HttpClientWithUrl,
    ) -> Result<ReleaseAsset> {
        let asset_name = github_asset_name(asset, os, arch)?;
        let mut searched = Vec::new();
        for release in releases {
            searched.push(release.tag_name.clone());
            if release.assets.iter().any(|entry| entry.name == asset_name) {
                // Falling back after an authentication failure would silently
                // downgrade trust. Only an absent asset allows another candidate.
                return Self::verified_release_asset(release, asset, os, arch, http_client).await;
            }
        }

        let searched = if searched.is_empty() {
            t!("No release").to_string()
        } else {
            searched.join(", ")
        };
        anyhow::bail!(
            "{}",
            t!(
                "No release carries the asset {asset}; searched: {releases}",
                asset = asset_name,
                releases = searched,
            )
        )
    }

    async fn fetch_release(
        this: &Entity<Self>,
        version: Option<Version>,
        cx: &mut AsyncApp,
    ) -> Result<GitHubRelease> {
        match version {
            Some(mut version) => {
                version.pre = semver::Prerelease::EMPTY;
                version.build = semver::BuildMetadata::EMPTY;
                Self::fetch_release_by_tag(this, &format!("v{version}"), cx).await
            }
            None => {
                Self::fetch_release_at_url(this, format!("{GITHUB_RELEASES_API_URL}/latest"), cx)
                    .await
            }
        }
    }

    async fn fetch_release_by_tag(
        this: &Entity<Self>,
        tag: &str,
        cx: &mut AsyncApp,
    ) -> Result<GitHubRelease> {
        let release =
            Self::fetch_release_at_url(this, format!("{GITHUB_RELEASES_API_URL}/tags/{tag}"), cx)
                .await?;
        anyhow::ensure!(
            release.tag_name == tag,
            "{}",
            t!(
                "Release tag {actual} does not match requested tag {expected}",
                actual = release.tag_name,
                expected = tag,
            )
        );
        Ok(release)
    }

    async fn fetch_release_at_url(
        this: &Entity<Self>,
        url: String,
        cx: &mut AsyncApp,
    ) -> Result<GitHubRelease> {
        let client = this.read_with(cx, |this, _| this.client.clone());
        let http_client = client.http_client();

        let request = http_client::http::Request::builder()
            .uri(url.as_str())
            .follow_redirects(RedirectPolicy::FollowAll)
            .timeout(RELEASE_REQUEST_TIMEOUT)
            .body(Default::default())?;
        let mut response = http_client.send(request).await?;
        let mut body = Vec::new();
        response.body_mut().read_to_end(&mut body).await?;

        anyhow::ensure!(
            response.status().is_success(),
            "failed to fetch release: {:?}",
            String::from_utf8_lossy(&body),
        );

        serde_json::from_slice(body.as_slice()).with_context(|| {
            format!(
                "error deserializing release {:?}",
                String::from_utf8_lossy(&body),
            )
        })
    }

    fn release_asset(
        release: &GitHubRelease,
        asset: &str,
        os: &str,
        arch: &str,
    ) -> Result<ReleaseAsset> {
        let asset_name = github_asset_name(asset, os, arch)?;
        let release_asset = release
            .assets
            .iter()
            .find(|release_asset| release_asset.name == asset_name)
            .with_context(|| {
                format!(
                    "release {} has no asset named {asset_name}",
                    release.tag_name
                )
            })?;

        Ok(ReleaseAsset {
            version: Self::tag_version(&release.tag_name).to_string(),
            url: release_asset.browser_download_url.clone(),
            digest: normalize_release_digest(release_asset.digest.clone()),
        })
    }

    /// Authenticates the release manifest before the caller is allowed to
    /// download anything. A signed manifest becomes the source of the asset
    /// digest; the digest check on the downloaded bytes still runs afterwards.
    async fn verified_release_asset(
        release: &GitHubRelease,
        asset: &str,
        os: &str,
        arch: &str,
        http_client: &HttpClientWithUrl,
    ) -> Result<ReleaseAsset> {
        Self::verified_release_asset_with_policy(
            release,
            asset,
            os,
            arch,
            http_client,
            signature_required(),
        )
        .await
    }

    async fn verified_release_asset_with_policy(
        release: &GitHubRelease,
        asset: &str,
        os: &str,
        arch: &str,
        http_client: &HttpClientWithUrl,
        require_signature: bool,
    ) -> Result<ReleaseAsset> {
        let asset_name = github_asset_name(asset, os, arch)?;
        let mut result = Self::release_asset(release, asset, os, arch)?;

        let Some(manifest_asset) = release
            .assets
            .iter()
            .find(|release_asset| release_asset.name == UPDATE_MANIFEST_ASSET_NAME)
        else {
            anyhow::ensure!(
                !require_signature,
                "{}",
                t!(
                    "Release {tag} has no signed update manifest; refusing unauthenticated download",
                    tag = release.tag_name,
                )
            );
            log::warn!(
                "release {} has no signed update manifest; publisher identity is not proven",
                release.tag_name
            );
            return Ok(result);
        };

        let signed_manifest =
            fetch_signed_update_manifest(&manifest_asset.browser_download_url, http_client).await?;
        verify_manifest(&signed_manifest, &result.version)?;

        let signed_digest = signed_manifest
            .manifest
            .digests
            .get(&asset_name)
            .with_context(|| format!("signed update manifest has no digest for {asset_name}"))?;
        let signed_digest = normalize_release_digest(Some(signed_digest.clone()))
            .context("signed update manifest has an empty asset digest")?;
        anyhow::ensure!(
            signed_digest.len() == 64 && signed_digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "signed update manifest digest for {asset_name} is not a SHA-256 hex string"
        );
        if let Some(github_digest) = result.digest.as_deref() {
            anyhow::ensure!(
                github_digest.eq_ignore_ascii_case(&signed_digest),
                "GitHub digest and signed update manifest disagree for {asset_name}"
            );
        }
        result.digest = Some(signed_digest);
        Ok(result)
    }

    fn tag_version(tag_name: &str) -> &str {
        let tag = tag_name
            .strip_prefix(REMOTE_SERVER_TAG_PREFIX)
            .unwrap_or(tag_name);
        tag.strip_prefix('v').unwrap_or(tag)
    }

    async fn update(
        this: Entity<Self>,
        check_type: UpdateCheckType,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let (client, installed_version, previous_status) = this.read_with(cx, |this, _| {
            (
                this.client.http_client(),
                this.current_version.clone(),
                this.status.clone(),
            )
        });

        Self::check_dependencies()?;

        let _update_lock = UpdateLock::try_acquire()?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Checking;
            log::info!("Auto Update: checking for updates");
            cx.notify();
        });

        // The release is read before the asset is looked up, so a release that
        // is not newer (or predates the current asset names) never fails the
        // check just because it is missing a file we would not download anyway.
        let release = Self::fetch_release(&this, None, cx).await?;
        let fetched_version = Self::tag_version(&release.tag_name).to_string();
        let newer_version = Self::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.clone(),
            previous_status.clone(),
        )?;

        let Some(newer_version) = newer_version else {
            log::info!("Auto Update: {fetched_version} is not newer, nothing to do");
            this.update(cx, |this, cx| {
                let status = match previous_status {
                    AutoUpdateStatus::Updated { .. } => previous_status,
                    _ => AutoUpdateStatus::Idle,
                };
                this.status = status;
                cx.notify();
            });
            return Ok(());
        };

        // An automatic check only announces the release: replacing the running
        // app stays the user's call. A manual check means they already asked
        // for it, so it goes all the way.
        let fetched_release_data =
            Self::verified_release_asset(&release, "zed", OS, ARCH, client.as_ref()).await?;

        if !check_type.is_manual() {
            let status = if Self::is_version_skipped(&newer_version, cx).await {
                log::info!("Auto Update: {newer_version} was skipped, not announcing it");
                match previous_status {
                    // An update that is already staged still needs its restart prompt.
                    AutoUpdateStatus::Updated { .. } => previous_status,
                    _ => AutoUpdateStatus::Idle,
                }
            } else {
                log::info!("Auto Update: announcing {newer_version}");
                let (github_digest, release_url) = announcement_metadata(&release);
                let digest = fetched_release_data
                    .digest
                    .as_ref()
                    .map(|digest| format!("sha256:{digest}"))
                    .or(github_digest);
                AutoUpdateStatus::Available {
                    version: newer_version,
                    digest,
                    release_url,
                }
            };
            this.update(cx, |this, cx| {
                this.status = status;
                cx.notify();
            });
            return Ok(());
        }

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Downloading {
                version: newer_version.clone(),
                progress: None,
            };
            cx.notify();
        });

        let installer_dir = InstallerDir::new()
            .await
            .context("Failed to create installer dir")?;
        let target_path = Self::target_path(&installer_dir).await?;
        let progress_entity = this.clone();
        let mut progress_cx = cx.clone();
        download_release(
            &target_path,
            fetched_release_data,
            client,
            move |progress| {
                progress_entity.update(&mut progress_cx, |this, cx| {
                    if let AutoUpdateStatus::Downloading {
                        progress: current_progress,
                        ..
                    } = &mut this.status
                    {
                        *current_progress = progress;
                        cx.notify();
                    }
                });
            },
        )
        .await
        .with_context(|| format!("Failed to download update to {}", target_path.display()))?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Installing {
                version: newer_version.clone(),
            };
            cx.notify();
        });

        #[cfg(test)]
        let install_result = match cx
            .try_read_global::<tests::InstallOverride, _>(|g, _| g.0.clone())
            .map(|test_install| test_install(&target_path, cx))
        {
            Some(result) => result,
            None => return Ok(()),
        };

        #[cfg(not(test))]
        let install_result = {
            let running_app_path = cx.update(|cx| cx.app_path())?;
            let background_executor = cx.background_executor().clone();
            let channel = cx.update(|cx| ReleaseChannel::global(cx).dev_name());
            cx.background_spawn(Self::install_release(
                installer_dir,
                target_path.clone(),
                running_app_path,
                channel,
                background_executor,
            ))
            .await
        };
        let new_binary_path = install_result
            .with_context(|| format!("Failed to install update at: {}", target_path.display()))?;
        if let Some(new_binary_path) = new_binary_path {
            cx.update(|cx| cx.set_restart_path(new_binary_path));
        }

        this.update(cx, |this, cx| {
            this.record_installed_update(&newer_version, cx)
                .detach_and_log_err(cx);
            this.status = AutoUpdateStatus::Updated {
                version: newer_version,
            };
            cx.notify();
        });
        Ok(())
    }

    fn check_if_fetched_version_is_newer(
        installed_version: Version,
        fetched_version: String,
        status: AutoUpdateStatus,
    ) -> Result<Option<Version>> {
        let fetched_version = fetched_version.parse::<Version>()?;
        let current_version = if let AutoUpdateStatus::Updated { version } = status {
            version
        } else {
            installed_version
        };
        Ok(Self::check_if_fetched_version_is_newer_non_nightly(
            current_version,
            fetched_version,
        ))
    }

    fn check_dependencies() -> Result<()> {
        #[cfg(target_os = "linux")]
        if which::which("rsync").is_err() {
            return Err(MissingDependencyError(
                t!(
                    "rsync is required for auto-updates but is not installed. {install_hint}",
                    install_hint = i18n::translate(linux_rsync_install_hint())
                )
                .to_string(),
            )
            .into());
        }

        #[cfg(target_os = "macos")]
        anyhow::ensure!(
            which::which("rsync").is_ok(),
            "{}",
            t!("Could not auto-update because the required rsync utility was not found.")
        );

        Ok(())
    }

    async fn target_path(installer_dir: &InstallerDir) -> Result<PathBuf> {
        let filename = match OS {
            "macos" => anyhow::Ok("Wu.dmg"),
            "linux" => Ok("wu.tar.gz"),
            "windows" => Ok("Wu.exe"),
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }?;

        Ok(installer_dir.path().join(filename))
    }

    #[cfg_attr(test, allow(dead_code))]
    async fn install_release(
        installer_dir: InstallerDir,
        target_path: PathBuf,
        running_app_path: PathBuf,
        channel: &str,
        background_executor: BackgroundExecutor,
    ) -> Result<Option<PathBuf>> {
        match OS {
            "macos" => {
                install_release_macos(
                    &installer_dir,
                    &target_path,
                    running_app_path,
                    &background_executor,
                )
                .await
            }
            "linux" => {
                install_release_linux(&installer_dir, &target_path, channel, running_app_path).await
            }
            "windows" => install_release_windows(&target_path).await,
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }
    }

    fn check_if_fetched_version_is_newer_non_nightly(
        mut installed_version: Version,
        fetched_version: Version,
    ) -> Option<Version> {
        // For non-nightly releases, ignore build and pre-release fields as they're not provided by our endpoints right now.
        installed_version.pre = semver::Prerelease::EMPTY;
        installed_version.build = semver::BuildMetadata::EMPTY;
        (fetched_version > installed_version).then_some(fetched_version)
    }

    pub fn set_should_show_update_notification(
        &self,
        should_show: bool,
        cx: &App,
    ) -> Task<Result<()>> {
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            if should_show {
                kvp.write_kvp(
                    SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string(),
                    "".to_string(),
                )
                .await?;
            } else {
                kvp.delete_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string())
                    .await?;
            }
            Ok(())
        })
    }

    /// Records that an update to `version` was staged, so the "updated"
    /// notification can be shown once that version is actually running.
    fn record_installed_update(&self, version: &Version, cx: &App) -> Task<Result<()>> {
        let kvp = KeyValueStore::global(cx);
        let version = version.to_string();
        cx.background_spawn(async move {
            kvp.write_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string(), version)
                .await
        })
    }

    pub fn should_show_update_notification(&self, cx: &App) -> Task<Result<bool>> {
        let kvp = KeyValueStore::global(cx);
        let mut running_version = self.current_version.clone();
        running_version.pre = semver::Prerelease::EMPTY;
        running_version.build = semver::BuildMetadata::EMPTY;
        cx.background_spawn(async move {
            let Some(recorded_version) = kvp.read_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY)? else {
                return Ok(false);
            };
            // An empty value was written by older builds that did not record
            // the version. A mismatch means the staged update was rolled back
            // or never applied, so the notification would be wrong.
            if recorded_version.is_empty() || recorded_version == running_version.to_string() {
                return Ok(true);
            }
            log::info!(
                "Auto Update: recorded update to {recorded_version} but {running_version} is running, not showing update notification"
            );
            kvp.delete_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string())
                .await?;
            Ok(false)
        })
    }
}

async fn verify_cached_remote_server(path: &Path, digest: &str) -> Result<()> {
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let bytes_read = file.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    verify_digest(hasher, Some(digest), &path.display().to_string())
}

async fn download_remote_server_binary(
    target_path: &PathBuf,
    release: ReleaseAsset,
    client: Arc<HttpClientWithUrl>,
) -> Result<()> {
    let temp = tempfile::Builder::new().tempfile_in(remote_servers_dir())?;
    let mut temp_file = File::create(&temp).await?;

    let mut response = client.get(&release.url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download remote server release: {:?}",
        response.status()
    );
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let body = response.body_mut();
    loop {
        let bytes_read = body.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        temp_file.write_all(&buffer[..bytes_read]).await?;
        hasher.update(&buffer[..bytes_read]);
    }
    temp_file.flush().await?;
    verify_digest(hasher, release.digest.as_deref(), &release.url)?;
    smol::fs::rename(&temp, &target_path).await?;

    Ok(())
}

async fn cleanup_remote_server_cache(
    platform_dir: &Path,
    keep_path: &Path,
    limit: usize,
) -> Result<()> {
    if limit == 0 {
        return Ok(());
    }

    let mut entries = smol::fs::read_dir(platform_dir).await?;
    let now = SystemTime::now();
    let mut candidates = Vec::new();

    while let Some(entry) = entries.next().await {
        let entry = entry?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("gz")) {
            continue;
        }

        let mtime = if path == keep_path {
            now
        } else {
            smol::fs::metadata(&path)
                .await
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        };

        candidates.push((path, mtime));
    }

    if candidates.len() <= limit {
        return Ok(());
    }

    candidates.sort_by(|(path_a, time_a), (path_b, time_b)| {
        time_b.cmp(time_a).then_with(|| path_a.cmp(path_b))
    });

    for (index, (path, _)) in candidates.into_iter().enumerate() {
        if index < limit || path == keep_path {
            continue;
        }

        if let Err(error) = smol::fs::remove_file(&path).await {
            log::warn!(
                "Failed to remove old remote server archive {:?}: {}",
                path,
                error
            );
        }
    }

    Ok(())
}

async fn download_release(
    target_path: &Path,
    release: ReleaseAsset,
    client: Arc<HttpClientWithUrl>,
    mut on_progress: impl FnMut(Option<f32>),
) -> Result<()> {
    let mut target_file = File::create(&target_path).await?;

    let mut response = client.get(&release.url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download update: {:?}",
        response.status()
    );

    let total_bytes = response
        .headers()
        .get(http_client::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|total_bytes| *total_bytes > 0);

    let mut downloaded_bytes: u64 = 0;
    let mut last_reported_percent: Option<u8> = None;
    let mut buffer = [0u8; 8192];
    let mut hasher = Sha256::new();
    let body = response.body_mut();
    loop {
        let bytes_read = body.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        target_file.write_all(&buffer[..bytes_read]).await?;
        hasher.update(&buffer[..bytes_read]);
        downloaded_bytes += bytes_read as u64;

        if let Some(total_bytes) = total_bytes {
            let fraction = (downloaded_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0);
            // Only report when the whole-number percentage changes to avoid notifying the UI on every chunk.
            let percent = (fraction * 100.0) as u8;
            if last_reported_percent != Some(percent) {
                last_reported_percent = Some(percent);
                on_progress(Some(fraction));
            }
        }
    }
    target_file.flush().await?;
    verify_digest(hasher, release.digest.as_deref(), &release.url)?;
    if total_bytes.is_some() && last_reported_percent != Some(100) {
        on_progress(Some(1.0));
    }
    log::info!("downloaded update. path:{:?}", target_path);

    Ok(())
}

async fn install_release_linux(
    temp_dir: &InstallerDir,
    downloaded_tar_gz: &Path,
    channel: &str,
    running_app_path: PathBuf,
) -> Result<Option<PathBuf>> {
    let home_dir = PathBuf::from(env::var("HOME").context("no HOME env var set")?);

    let extracted = temp_dir.path().join("wu");
    fs::create_dir_all(&extracted)
        .await
        .context("failed to create directory into which to extract update")?;

    let mut cmd = new_command("tar");
    cmd.arg("-xzf")
        .arg(&downloaded_tar_gz)
        .arg("-C")
        .arg(&extracted);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to extract: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to extract {:?} to {:?}: {:?}",
        downloaded_tar_gz,
        extracted,
        String::from_utf8_lossy(&output.stderr)
    );

    let suffix = if channel != "stable" {
        format!("-{}", channel)
    } else {
        String::default()
    };
    let app_folder_name = format!("ide{}.app", suffix);

    let from = extracted.join(&app_folder_name);
    let mut to = home_dir.join(".local");

    let expected_suffix = format!("{}/libexec/ide", app_folder_name);

    if let Some(prefix) = running_app_path
        .to_str()
        .and_then(|str| str.strip_suffix(&expected_suffix))
    {
        to = PathBuf::from(prefix);
    }

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete"]).arg(&from).arg(&to);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy Wu update from {:?} to {:?}: {:?}",
        from,
        to,
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(Some(to.join(expected_suffix)))
}

async fn install_release_macos(
    temp_dir: &InstallerDir,
    downloaded_dmg: &Path,
    running_app_path: PathBuf,
    background_executor: &BackgroundExecutor,
) -> Result<Option<PathBuf>> {
    let running_app_filename = running_app_path
        .file_name()
        .with_context(|| format!("invalid running app path {running_app_path:?}"))?;

    let mut cmd = new_command("hdiutil");
    cmd.args(["attach", "-nobrowse"])
        .arg(&downloaded_dmg)
        .arg("-mountroot")
        .arg(temp_dir.path());
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to mount: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to mount: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The mounted volume is named after whatever the release bundle shipped,
    // so the mount point has to come from `hdiutil` rather than a guess. It
    // prints one tab-separated line per mounted filesystem, mount point last.
    let mount_path = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split('\t').next_back())
        .map(|mount_point| PathBuf::from(mount_point.trim()))
        .rfind(|mount_point| mount_point.join(running_app_filename).exists())
        .with_context(|| {
            format!(
                "no mounted volume in {downloaded_dmg:?} contains {}: {}",
                running_app_filename.to_string_lossy(),
                String::from_utf8_lossy(&output.stdout)
            )
        })?;

    let mut mounted_app_path: OsString = mount_path.join(running_app_filename).into();

    mounted_app_path.push("/");

    let unmounter = MacOsUnmounter {
        mount_path: mount_path.clone(),
        background_executor,
    };

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete", "--exclude", "Icon?"])
        .arg(&mounted_app_path)
        .arg(&running_app_path);
    let rsync_output = cmd.output().await;

    // Await the unmount (even if rsync failed) so that the installer temp dir
    // can be deleted once this function returns.
    unmounter.unmount().await;

    let output = rsync_output.with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy app: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(None)
}

/// Removes stale installer dirs from the system temp dir. Older Zed versions
/// leaked one per update by deleting the dir while the downloaded disk image
/// was still mounted inside it, which made the deletion fail silently.
#[cfg(any(rust_analyzer, all(not(target_os = "windows"), not(test))))]
async fn cleanup_stale_installer_dirs() {
    const STALE_INSTALLER_DIR_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    let temp_dir = std::env::temp_dir();
    let Ok(mut entries) = fs::read_dir(&temp_dir).await else {
        log::warn!("failed to read temp dir {temp_dir:?} while cleaning up installer dirs");
        return;
    };
    while let Some(entry) = entries.next().await {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(INSTALLER_DIR_PREFIX)
        {
            continue;
        }
        // Leave recent dirs alone, as they may belong to an update currently
        // in progress in another Zed instance.
        let is_stale = entry.metadata().await.ok().is_some_and(|metadata| {
            metadata.is_dir()
                && metadata.modified().ok().is_some_and(|modified| {
                    SystemTime::now()
                        .duration_since(modified)
                        .is_ok_and(|age| age > STALE_INSTALLER_DIR_AGE)
                })
        });
        if is_stale {
            if let Err(error) = fs::remove_dir_all(entry.path()).await {
                log::warn!(
                    "failed to remove stale installer dir {:?}: {error}",
                    entry.path()
                );
            } else {
                log::info!("removed stale installer dir {:?}", entry.path());
            }
        }
    }
}

async fn cleanup_windows() -> Result<()> {
    let parent = std::env::current_exe()?
        .parent()
        .context("No parent dir for IDE.exe")?
        .to_owned();

    // keep in sync with crates/auto_update_helper/src/updater.rs. `updates` and
    // `install` hold a staged update until the helper applies it, so only their
    // empty leftovers are removed; `old` is safe to clear entirely.
    for (directory_name, recursive) in [("updates", false), ("install", false), ("old", true)] {
        let directory = parent.join(directory_name);
        if smol::fs::metadata(&directory).await.is_err() {
            continue;
        }
        let result = if recursive {
            smol::fs::remove_dir_all(&directory).await
        } else {
            smol::fs::remove_dir(&directory).await
        };
        match result {
            Ok(()) => log::info!("removed leftover update directory {directory:?}"),
            Err(error) => {
                log::info!("left update directory {directory:?} in place: {error}")
            }
        }
    }

    Ok(())
}

async fn install_release_windows(downloaded_installer: &Path) -> Result<Option<PathBuf>> {
    let mut cmd = new_command(downloaded_installer);
    cmd.arg("/verysilent")
        .arg("/update=true")
        .arg("/MERGETASKS=!desktopicon");
    let output = cmd.output().await?;
    anyhow::ensure!(
        output.status.success(),
        "failed to start installer: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    // We return the path to the update helper program, because it will
    // perform the final steps of the update process, copying the new binary,
    // deleting the old one, and launching the new binary.
    let helper_path = std::env::current_exe()?
        .parent()
        .context("No parent dir for IDE.exe")?
        .join("tools")
        .join("auto_update_helper.exe");
    Ok(Some(helper_path))
}

pub async fn finalize_auto_update_on_quit() {
    let Some(installer_path) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("updates")))
    else {
        return;
    };

    // The installer will create a flag file after it finishes updating
    let flag_file = installer_path.join("versions.txt");
    if flag_file.exists()
        && let Some(helper) = installer_path
            .parent()
            .map(|p| p.join("tools").join("auto_update_helper.exe"))
    {
        let mut command = util::command::new_command(helper);
        command.arg("--launch");
        command.arg("false");
        if let Ok(mut cmd) = command.spawn() {
            _ = cmd.status().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use client::Client;
    use futures::channel::oneshot;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};
    use settings::default_settings;
    use std::{
        rc::Rc,
        sync::{
            Arc,
            atomic::{self, AtomicBool},
        },
    };
    use tempfile::tempdir;

    use super::update_manifest::{
        DEVELOPMENT_DIGEST, DEVELOPMENT_OTHER_VERSION_MANIFEST_JSON,
        DEVELOPMENT_VALID_MANIFEST_JSON,
    };

    #[ctor::ctor(unsafe)]
    fn init_logger() {
        zlog::init_test();
    }

    use super::*;

    pub(super) struct InstallOverride(pub Rc<dyn Fn(&Path, &AsyncApp) -> Result<Option<PathBuf>>>);
    impl Global for InstallOverride {}

    #[test]
    fn empty_release_digest_is_none_not_some_empty() {
        assert_eq!(normalize_release_digest(None), None);
        assert_eq!(normalize_release_digest(Some(String::new())), None);
        assert_eq!(
            normalize_release_digest(Some("sha256:abc123".to_string())),
            Some("abc123".to_string())
        );
        assert_eq!(
            normalize_release_digest(Some("abc123".to_string())),
            Some("abc123".to_string())
        );
    }

    #[gpui::test]
    fn test_auto_update_defaults_to_true(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut store = SettingsStore::new(cx, &settings::default_settings());
            store
                .set_default_settings(&default_settings(), cx)
                .expect("Unable to set default settings");
            store
                .set_user_settings("{}", cx)
                .expect("Unable to set user settings");
            cx.set_global(store);
            assert!(AutoUpdateSetting::get_global(cx).0);
        });
    }

    #[gpui::test]
    async fn test_auto_update_downloads(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        let release_available = Arc::new(AtomicBool::new(false));

        let (dmg_tx, dmg_rx) = oneshot::channel::<String>();

        cx.update(|cx| {
            // Pin what this test needs instead of inheriting the shipped default,
            // which has changed direction before.
            let mut store = SettingsStore::new(cx, &default_settings());
            store
                .set_default_settings(&default_settings(), cx)
                .expect("Unable to set default settings");
            store
                .set_user_settings(r#"{ "auto_update": true }"#, cx)
                .expect("Unable to set user settings");
            cx.set_global(store);

            let current_version = semver::Version::new(0, 100, 0);
            release_channel::init_test(current_version, ReleaseChannel::Stable, cx);

            let release_available = Arc::clone(&release_available);
            let dmg_rx = Arc::new(parking_lot::Mutex::new(Some(dmg_rx)));
            let fake_client_http = FakeHttpClient::create(move |req| {
                let release_available = release_available.load(atomic::Ordering::Relaxed);
                let dmg_rx = dmg_rx.clone();
                async move {
                if req.uri().path() == "/repos/Fenghu146/wuIDE/releases/latest" {
                    let (tag_name, download_url) = if release_available {
                        ("v0.100.1", "https://test.example/new-download")
                    } else {
                        ("v0.100.0", "https://test.example/old-download")
                    };
                    let asset_name = github_asset_name("zed", OS, ARCH)?;
                    let release = serde_json::json!({
                        "tag_name": tag_name,
                        "html_url": format!("https://github.com/Fenghu146/wuIDE/releases/tag/{tag_name}"),
                        "assets": [{
                            "name": asset_name,
                            "browser_download_url": download_url,
                            "digest": format!("sha256:{:x}", Sha256::digest(b"<fake-zed-update>")),
                        }],
                    });
                    return Ok(Response::builder()
                        .status(200)
                        .body(release.to_string().into())
                        .unwrap());
                } else if req.uri().path() == "/new-download" {
                    return Ok(Response::builder().status(200).body({
                        let dmg_rx = dmg_rx.lock().take().unwrap();
                        dmg_rx.await.unwrap().into()
                    }).unwrap());
                }
                Ok(Response::builder().status(404).body("".into()).unwrap())
                }
            });
            let client = Client::new(fake_client_http);
            crate::init(client, cx);
        });

        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        cx.background_executor.run_until_parked();

        auto_updater.read_with(cx, |updater, _| {
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
            assert_eq!(updater.current_version(), semver::Version::new(0, 100, 0));
        });

        release_available.store(true, atomic::Ordering::SeqCst);
        cx.background_executor.advance_clock(POLL_INTERVAL);
        cx.background_executor.run_until_parked();

        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let ready = auto_updater.read_with(cx, |updater, _| {
                matches!(updater.status(), AutoUpdateStatus::Available { .. })
                    && updater.pending_poll.is_none()
            });
            if ready {
                break;
            }
        }
        // An automatic check only announces the release; nothing is downloaded
        // until the user approves it.
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Available {
                version: semver::Version::new(0, 100, 1),
                digest: Some(format!("sha256:{:x}", Sha256::digest(b"<fake-zed-update>"))),
                release_url: Some(
                    "https://github.com/Fenghu146/wuIDE/releases/tag/v0.100.1".to_owned()
                ),
            }
        );

        auto_updater.update(cx, |updater, cx| updater.install_available_update(cx));

        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let status = auto_updater.read_with(cx, |updater, _| updater.status());
            if !matches!(status, AutoUpdateStatus::Available { .. }) {
                break;
            }
        }
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Downloading {
                version: semver::Version::new(0, 100, 1),
                progress: None,
            }
        );

        dmg_tx.send("<fake-zed-update>".to_owned()).unwrap();

        let tmp_dir = Arc::new(tempdir().unwrap());

        cx.update(|cx| {
            let tmp_dir = tmp_dir.clone();
            cx.set_global(InstallOverride(Rc::new(move |target_path, _cx| {
                let tmp_dir = tmp_dir.clone();
                let dest_path = tmp_dir.path().join("zed");
                std::fs::copy(&target_path, &dest_path)?;
                Ok(Some(dest_path))
            })));
        });

        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let status = auto_updater.read_with(cx, |updater, _| updater.status());
            if !matches!(status, AutoUpdateStatus::Downloading { .. }) {
                break;
            }
        }
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Updated {
                version: semver::Version::new(0, 100, 1)
            }
        );
        let will_restart = cx.expect_restart();
        cx.update(|cx| cx.restart()).expect("restart was rejected");
        let (path, arguments) = will_restart.await.unwrap();
        assert!(arguments.is_empty());
        let path = path.unwrap();
        assert_eq!(path, tmp_dir.path().join("zed"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "<fake-zed-update>");
    }

    #[gpui::test]
    async fn test_download_release_reports_progress(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let body = vec![0u8; 20_000];
        let content_length = body.len();

        let client = FakeHttpClient::create(move |_req| {
            let body = body.clone();
            async move {
                Ok(Response::builder()
                    .status(200)
                    .header(
                        http_client::http::header::CONTENT_LENGTH,
                        body.len().to_string(),
                    )
                    .body(body.into())
                    .unwrap())
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("zed-download");
        let release = ReleaseAsset {
            version: "1.0.0".to_string(),
            url: "https://test.example/download".to_string(),
            digest: None,
        };

        let reported = Rc::new(std::cell::RefCell::new(Vec::<f32>::new()));
        download_release(&target_path, release, client, {
            let reported = reported.clone();
            move |fraction| {
                if let Some(fraction) = fraction {
                    reported.borrow_mut().push(fraction);
                }
            }
        })
        .await
        .unwrap();

        let reported = reported.borrow();
        assert!(
            reported.len() >= 2,
            "expected progress to be reported across multiple reads, got {reported:?}"
        );
        assert_eq!(
            reported.last().copied(),
            Some(1.0),
            "download should finish at 100%"
        );
        for fraction in reported.iter() {
            assert!(
                (0.0..=1.0).contains(fraction),
                "progress {fraction} out of range"
            );
        }
        for pair in reported.windows(2) {
            assert!(
                pair[0] <= pair[1],
                "progress must not decrease: {reported:?}"
            );
        }

        let downloaded_len = std::fs::metadata(&target_path).unwrap().len();
        assert_eq!(downloaded_len, content_length as u64);
    }

    #[gpui::test]
    async fn test_download_release_without_content_length_reports_no_progress(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();

        let body = vec![0u8; 20_000];
        let content_length = body.len();

        let client = FakeHttpClient::create(move |_req| {
            let body = body.clone();
            async move { Ok(Response::builder().status(200).body(body.into()).unwrap()) }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("zed-download");
        let release = ReleaseAsset {
            version: "1.0.0".to_string(),
            url: "https://test.example/download".to_string(),
            digest: None,
        };

        let reported = Rc::new(std::cell::RefCell::new(Vec::<Option<f32>>::new()));
        download_release(&target_path, release, client, {
            let reported = reported.clone();
            move |fraction| {
                reported.borrow_mut().push(fraction);
            }
        })
        .await
        .unwrap();

        assert!(
            reported.borrow().is_empty(),
            "progress should not be reported when the total size is unknown, got {:?}",
            reported.borrow()
        );

        let downloaded_len = std::fs::metadata(&target_path).unwrap().len();
        assert_eq!(downloaded_len, content_length as u64);
    }

    #[test]
    fn test_announcement_metadata_is_optional() {
        let release: GitHubRelease = serde_json::from_value(serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [],
        }))
        .expect("a release without a URL or published digest still deserializes");

        assert_eq!(announcement_metadata(&release), (None, None));
    }

    #[test]
    fn test_empty_announcement_metadata_becomes_none() {
        let asset_name = github_asset_name("zed", OS, ARCH).expect("test platform has an asset");
        let release: GitHubRelease = serde_json::from_value(serde_json::json!({
            "tag_name": "v1.2.3",
            "html_url": "",
            "assets": [{
                "name": asset_name,
                "browser_download_url": "https://test.example/empty",
                "digest": "",
            }],
        }))
        .expect("empty release metadata still deserializes");

        assert!(release.html_url.is_empty());
        assert_eq!(
            release
                .assets
                .first()
                .and_then(|asset| asset.digest.as_deref()),
            Some("")
        );
        assert_eq!(announcement_metadata(&release), (None, None));
    }

    #[test]
    fn test_digest_preview() {
        assert_eq!(
            digest_preview("sha256:0123456789abcdef0123456789abcdef"),
            "sha256:0123456789ab…"
        );
        assert_eq!(digest_preview("0123456789abcdef"), "sha256:0123456789ab…");
        assert_eq!(digest_preview("sha256:abc123"), "sha256:abc123");
    }

    fn release_with_manifest(asset_name: &str) -> Result<GitHubRelease> {
        serde_json::from_value(serde_json::json!({
            "tag_name": "v1.2.3",
            "html_url": "https://test.example/releases/tag/v1.2.3",
            "assets": [
                {
                    "name": asset_name,
                    "browser_download_url": "https://test.example/download",
                    "digest": format!("sha256:{DEVELOPMENT_DIGEST}"),
                },
                {
                    "name": UPDATE_MANIFEST_ASSET_NAME,
                    "browser_download_url": "https://test.example/manifest",
                },
            ],
        }))
        .context("building a release with a manifest")
    }

    #[gpui::test]
    async fn test_signed_manifest_supplies_the_verified_digest(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let asset_name = github_asset_name("zed", OS, ARCH)?;
            let release = release_with_manifest(&asset_name)?;
            let http_client = FakeHttpClient::create(|request| async move {
                match request.uri().path() {
                    "/manifest" => Ok(Response::builder()
                        .status(200)
                        .body(DEVELOPMENT_VALID_MANIFEST_JSON.into())?),
                    "/download" => Ok(Response::builder()
                        .status(200)
                        .body("<fake-zed-update>".into())?),
                    _ => Ok(Response::builder().status(404).body("".into())?),
                }
            });

            let asset = AutoUpdater::verified_release_asset(
                &release,
                "zed",
                OS,
                ARCH,
                http_client.as_ref(),
            )
            .await?;
            assert_eq!(asset.digest.as_deref(), Some(DEVELOPMENT_DIGEST));

            let temp_dir = tempdir()?;
            let target_path = temp_dir.path().join("download");
            download_release(&target_path, asset, http_client, |_| {}).await?;
            assert_eq!(std::fs::read_to_string(&target_path)?, "<fake-zed-update>");
            Ok(())
        }
        .await;
        if let Err(error) = result {
            panic!("signed manifest test failed: {error:#}");
        }
    }

    #[gpui::test]
    async fn test_untrusted_manifests_stop_before_the_asset_download(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let asset_name = github_asset_name("zed", OS, ARCH)?;
            let release = release_with_manifest(&asset_name)?;

            let tampered_digest =
                DEVELOPMENT_VALID_MANIFEST_JSON.replace(DEVELOPMENT_DIGEST, &"0".repeat(64));
            let mut unsigned: serde_json::Value =
                serde_json::from_str(DEVELOPMENT_VALID_MANIFEST_JSON)?;
            match unsigned
                .as_object_mut()
                .and_then(|object| object.remove("signature"))
            {
                Some(signature) => assert!(!signature.as_str().unwrap_or_default().is_empty()),
                None => anyhow::bail!("test vector has no signature field"),
            }

            for manifest in [
                tampered_digest,
                unsigned.to_string(),
                DEVELOPMENT_OTHER_VERSION_MANIFEST_JSON.to_string(),
            ] {
                let asset_requested = Arc::new(AtomicBool::new(false));
                let http_client = {
                    let asset_requested = Arc::clone(&asset_requested);
                    FakeHttpClient::create(move |request| {
                        let asset_requested = Arc::clone(&asset_requested);
                        let manifest = manifest.clone();
                        async move {
                            match request.uri().path() {
                                "/manifest" => Ok(Response::builder()
                                    .status(200)
                                    .body(manifest.into())?),
                                "/download" => {
                                    asset_requested.store(true, atomic::Ordering::SeqCst);
                                    Ok(Response::builder()
                                        .status(200)
                                        .body("<fake-zed-update>".into())?)
                                }
                                _ => Ok(Response::builder().status(404).body("".into())?),
                            }
                        }
                    })
                };

                assert!(AutoUpdater::verified_release_asset(
                    &release,
                    "zed",
                    OS,
                    ARCH,
                    http_client.as_ref()
                )
                .await
                .is_err());
                assert!(!asset_requested.load(atomic::Ordering::SeqCst));
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            panic!("untrusted manifest test failed: {error:#}");
        }
    }

    #[gpui::test]
    async fn test_strict_release_policy_rejects_unsigned_ide_and_remote_assets(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let http_client = FakeHttpClient::create(|_request| async move {
                anyhow::bail!("no asset should be requested without a signed manifest")
            });
            for asset in ["zed", "wu-remote-server"] {
                let asset_name = github_asset_name(asset, OS, ARCH)?;
                let mut release = release_with_manifest(&asset_name)?;
                release
                    .assets
                    .retain(|asset| asset.name != UPDATE_MANIFEST_ASSET_NAME);
                let error = AutoUpdater::verified_release_asset_with_policy(
                    &release,
                    asset,
                    OS,
                    ARCH,
                    http_client.as_ref(),
                    true,
                )
                .await
                .expect_err("strict policy must reject unsigned releases");
                assert!(
                    error
                        .to_string()
                        .contains("refusing unauthenticated download")
                );
            }
            Ok(())
        }
        .await;
        result.expect("strict release policy");
    }

    #[gpui::test]
    async fn test_remote_server_rejects_invalid_manifest_instead_of_falling_back(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let asset_name = github_asset_name("wu-remote-server", "linux", "x86_64")?;
            let mut invalid = release_with_manifest(&asset_name)?;
            invalid.tag_name = "remote-server-v1.2.3".to_string();
            let legacy = release_with_remote_server_asset("v1.2.3", true)?;
            let http_client = FakeHttpClient::create(|_request| async move {
                Ok(Response::builder().status(200).body("{}".into())?)
            });
            assert!(
                AutoUpdater::find_release_asset(
                    &[invalid, legacy],
                    "wu-remote-server",
                    "linux",
                    "x86_64",
                    http_client.as_ref(),
                )
                .await
                .is_err()
            );
            Ok(())
        }
        .await;
        result.expect("remote release downgrade protection");
    }

    #[gpui::test]
    async fn test_cached_remote_server_digest_detects_tampering(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let directory = tempdir()?;
            let archive = directory.path().join("remote.gz");
            let digest = format!("{:x}", Sha256::digest(b"original"));
            std::fs::write(&archive, b"original")?;
            verify_cached_remote_server(&archive, &digest).await?;
            std::fs::write(&archive, b"changed")?;
            assert!(
                verify_cached_remote_server(&archive, &digest)
                    .await
                    .is_err()
            );
            Ok(())
        }
        .await;
        result.expect("cached remote server digest");
    }

    #[test]
    fn test_verify_digest() {
        const EMPTY_SHA256: &str =
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

        assert!(verify_digest(Sha256::new(), Some(EMPTY_SHA256), "https://test.example/a").is_ok());
        assert!(
            verify_digest(
                Sha256::new(),
                Some(&EMPTY_SHA256.to_uppercase()),
                "https://test.example/a"
            )
            .is_ok()
        );
        assert!(verify_digest(Sha256::new(), Some("deadbeef"), "https://test.example/a").is_err());
        // Releases published before GitHub reported digests still update.
        assert!(verify_digest(Sha256::new(), None, "https://test.example/a").is_ok());
    }

    #[test]
    fn test_skipped_version_stays_quiet_until_a_higher_one_ships() {
        let candidate = Version::new(1, 2, 3);

        assert!(AutoUpdater::skipped_record_covers(Some("1.2.3"), &candidate));
        assert!(AutoUpdater::skipped_record_covers(Some("1.2.4"), &candidate));
        assert!(!AutoUpdater::skipped_record_covers(Some("1.2.2"), &candidate));
        assert!(!AutoUpdater::skipped_record_covers(None, &candidate));
        assert!(!AutoUpdater::skipped_record_covers(
            Some("not-a-version"),
            &candidate
        ));
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 0);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), Some(fetched_version));
    }

    fn release_with_remote_server_asset(tag_name: &str, with_asset: bool) -> Result<GitHubRelease> {
        let asset_name = github_asset_name("wu-remote-server", "linux", "x86_64")?;
        let assets = if with_asset {
            serde_json::json!([{
                "name": asset_name,
                "browser_download_url": "https://test.example/download",
                "digest": "",
            }])
        } else {
            serde_json::json!([])
        };

        serde_json::from_value(serde_json::json!({
            "tag_name": tag_name,
            "html_url": "",
            "assets": assets,
        }))
        .context("building a release")
    }

    #[test]
    fn test_remote_server_release_tag_follows_the_ide_release() {
        // A client that knows its version names the release of the remote
        // server directly.
        assert_eq!(
            AutoUpdater::remote_server_release_tags(Some(&Version::new(1, 6, 0)), None),
            vec!["remote-server-v1.6.0".to_string()]
        );
        // A client that does not know its version takes the tag of the IDE
        // release it uses, which is the case of a Dev build over WSL.
        assert_eq!(
            AutoUpdater::remote_server_release_tags(None, Some("v1.6.0")),
            vec!["remote-server-v1.6.0".to_string()]
        );
        assert_eq!(
            AutoUpdater::remote_server_release_tags(None, Some("v1.6.0-beta.1")),
            vec!["remote-server-v1.6.0-beta.1".to_string()]
        );
        assert!(AutoUpdater::remote_server_release_tags(None, None).is_empty());
    }

    #[gpui::test]
    async fn test_remote_server_asset_comes_from_the_release_of_its_own(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let http_client = FakeHttpClient::create(|_request| async move {
                Ok(Response::builder().status(404).body("".into())?)
            });

            // The IDE release of v1.6.0 no longer carries the remote server,
            // the release of its own does.
            let ide_release = release_with_remote_server_asset("v1.6.0", false)?;
            let remote_server_release =
                release_with_remote_server_asset("remote-server-v1.6.0", true)?;

            let asset = AutoUpdater::find_release_asset(
                &[ide_release, remote_server_release],
                "wu-remote-server",
                "linux",
                "x86_64",
                http_client.as_ref(),
            )
            .await?;

            assert_eq!(asset.version, "1.6.0");
            assert_eq!(asset.url, "https://test.example/download");
            Ok(())
        }
        .await;
        if let Err(error) = result {
            panic!("remote server release test failed: {error:#}");
        }
    }

    #[gpui::test]
    async fn test_missing_remote_server_asset_names_the_searched_releases(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let result: Result<()> = async {
            let http_client = FakeHttpClient::create(|_request| async move {
                Ok(Response::builder().status(404).body("".into())?)
            });

            let ide_release = release_with_remote_server_asset("v1.6.0", false)?;
            let error = AutoUpdater::find_release_asset(
                &[ide_release],
                "wu-remote-server",
                "linux",
                "x86_64",
                http_client.as_ref(),
            )
            .await
            .expect_err("the release carries no remote server");

            let message = error.to_string();
            assert!(message.contains("wu-remote-server-linux-x86_64.gz"), "{message}");
            assert!(message.contains("v1.6.0"), "{message}");
            Ok(())
        }
        .await;
        if let Err(error) = result {
            panic!("missing remote server test failed: {error:#}");
        }
    }

    #[test]
    fn test_build_metadata_is_ignored_when_comparing_versions() {
        // Release builds carry the channel and commit sha in the build metadata,
        // so a plain `v1.4.5` tag has to count as an upgrade from
        // `1.4.4+dev.<sha>`.
        let installed: semver::Version = "1.4.4+dev.fabdc259e4afa9e585661bedd9137c6fe76e164e"
            .parse()
            .unwrap();

        assert_eq!(
            AutoUpdater::check_if_fetched_version_is_newer(
                installed.clone(),
                "1.4.5".to_string(),
                AutoUpdateStatus::Idle,
            )
            .unwrap(),
            Some(semver::Version::new(1, 4, 5))
        );
        assert_eq!(
            AutoUpdater::check_if_fetched_version_is_newer(
                installed,
                "1.4.4".to_string(),
                AutoUpdateStatus::Idle,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: semver::Version::new(1, 0, 1),
        };
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: semver::Version::new(1, 0, 1),
        };
        let fetched_version = semver::Version::new(1, 0, 2);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), Some(fetched_version));
    }
}
