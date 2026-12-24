use super::acp_pi::*;
use super::*;
use futures::StreamExt as _;
use std::ffi::{OsStr, OsString};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn set(overrides: &[(&'static str, Option<&OsStr>)]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let saved = overrides
            .iter()
            .map(|(name, _)| (*name, std::env::var_os(name)))
            .collect();
        for (name, value) in overrides {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        Self {
            saved,
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

fn identity_value<'a>(
    identity: &'a [(&'static str, OsString)],
    name: &str,
) -> Option<&'a OsStr> {
    identity
        .iter()
        .find(|(variable, _)| *variable == name)
        .map(|(_, value)| value.as_os_str())
}

#[test]
fn pi_forwards_explicit_git_identity_variables() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n name = From Config\n email = config@example.com\n",
    )
    .unwrap();

    let _guard = EnvGuard::set(&[
        ("GIT_AUTHOR_NAME", Some(OsStr::new("Author From Env"))),
        ("GIT_AUTHOR_EMAIL", Some(OsStr::new("author@example.com"))),
        ("GIT_COMMITTER_NAME", Some(OsStr::new("Committer From Env"))),
        ("GIT_COMMITTER_EMAIL", Some(OsStr::new("committer@example.com"))),
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    let identity = git_identity_env();
    assert_eq!(identity.len(), 4, "explicit identity must win over the config");
    assert_eq!(
        identity_value(&identity, "GIT_AUTHOR_NAME"),
        Some(OsStr::new("Author From Env"))
    );
    assert_eq!(
        identity_value(&identity, "GIT_AUTHOR_EMAIL"),
        Some(OsStr::new("author@example.com"))
    );
    assert_eq!(
        identity_value(&identity, "GIT_COMMITTER_NAME"),
        Some(OsStr::new("Committer From Env"))
    );
    assert_eq!(
        identity_value(&identity, "GIT_COMMITTER_EMAIL"),
        Some(OsStr::new("committer@example.com"))
    );
}

#[test]
fn pi_derives_git_identity_from_the_real_home_and_mirrors_its_config() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(&pi_home).unwrap();
    let config = "[user]\n\tname = Real Person\n\temail = real@example.com\n";
    std::fs::write(home.join(".gitconfig"), config).unwrap();

    let _guard = EnvGuard::set(&[
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    let identity = git_identity_env();
    assert_eq!(identity.len(), 4);
    for variable in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
        assert_eq!(identity_value(&identity, variable), Some(OsStr::new("Real Person")));
    }
    for variable in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
        assert_eq!(identity_value(&identity, variable), Some(OsStr::new("real@example.com")));
    }

    mirror_git_config(&pi_home);
    assert_eq!(
        std::fs::read_to_string(pi_home.join(".gitconfig")).unwrap(),
        config
    );
}

#[test]
fn pi_falls_back_to_userprofile_when_home_is_unset() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(&pi_home).unwrap();
    let config = "[user]\n name = Profile Person\n email = profile@example.com\n";
    std::fs::write(profile.join(".gitconfig"), config).unwrap();

    let _guard = EnvGuard::set(&[
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
        ("HOME", None),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    let identity = git_identity_env();
    assert_eq!(identity.len(), 4);
    for variable in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
        assert_eq!(identity_value(&identity, variable), Some(OsStr::new("Profile Person")));
    }
    for variable in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
        assert_eq!(
            identity_value(&identity, variable),
            Some(OsStr::new("profile@example.com"))
        );
    }
    mirror_git_config(&pi_home);
    assert_eq!(
        std::fs::read_to_string(pi_home.join(".gitconfig")).unwrap(),
        config
    );
}

#[test]
fn pi_git_config_keeps_an_edit_made_inside_the_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    let original = "[http]\n\tproxy = http://proxy:3128\n[user]\n\tname = Real Person\n";
    std::fs::write(home.join(".gitconfig"), original).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    // The first launch seeds the copy from the real config.
    mirror_git_config(&pi_home);
    let copy = pi_home.join(".gitconfig");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), original);

    // The agent runs `git config --global --unset http.proxy` in a session.
    let edited = "[user]\n\tname = Real Person\n";
    std::fs::write(&copy, edited).unwrap();

    // A launch with no change outside keeps the edit.
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);

    // So does a launch after the user changed the real config.
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = Someone Else\n").unwrap();
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
}

#[test]
fn pi_git_config_follows_the_real_config_while_the_copy_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = First\n").unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    mirror_git_config(&pi_home);
    let copy = pi_home.join(".gitconfig");

    // The user sets a proxy in the real config; nothing touched the copy, so
    // the launch still mirrors it.
    let updated = "[http]\n\tproxy = http://proxy:8080\n[user]\n\tname = First\n";
    std::fs::write(home.join(".gitconfig"), updated).unwrap();
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), updated);
}

#[test]
fn pi_git_config_failed_refresh_keeps_the_copy_for_the_next_launch() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    let original = "[user]\n\tname = Real Person\n";
    std::fs::write(home.join(".gitconfig"), original).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    mirror_git_config(&pi_home);
    let copy = pi_home.join(".gitconfig");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), original);

    // The user changes the real config, but the refresh fails after writing
    // only part of the new contents, as a full disk would.
    let updated = "[http]\n\tproxy = http://proxy:8080\n[user]\n\tname = Real Person\n";
    std::fs::write(home.join(".gitconfig"), updated).unwrap();
    let write = |file: &mut std::fs::File| {
        use std::io::Write as _;
        file.write_all(b"[http]\n\tproxy = ht")?;
        Err(std::io::Error::other("no space left on device"))
    };
    assert!(write_file_atomically_with(&copy, write).is_err());

    // The failed attempt left neither a damaged copy nor a stray temp file,
    // so the next launch still matches the record and mirrors the real file.
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), original);
    assert_eq!(std::fs::read_dir(&pi_home).unwrap().count(), 2);
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), updated);
}

#[test]
fn pi_git_config_keeps_an_old_copy_that_is_newer_than_the_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    // A mirror from an earlier launch, edited in the sandbox after it, with
    // no ledger because the copy predates this bookkeeping.
    std::fs::write(
        home.join(".gitconfig"),
        "[http]\n\tproxy = http://proxy:3128\n",
    )
    .unwrap();
    let copy = pi_home.join(".gitconfig");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let edited = "[user]\n\tname = Real Person\n";
    std::fs::write(&copy, edited).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
    // A later launch must not read the kept edit as a mirror of its own and
    // overwrite it.
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
}

#[test]
fn pi_git_config_keeps_an_adopted_edit_after_the_real_config_changes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(
        home.join(".gitconfig"),
        "[http]\n\tproxy = http://proxy:3128\n",
    )
    .unwrap();
    let copy = pi_home.join(".gitconfig");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let edited = "[user]\n\tname = Real Person\n";
    std::fs::write(&copy, edited).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    // Adopting a legacy copy records that the edit is the sandbox's, not
    // another mirror we wrote.
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
    let record = std::fs::read_to_string(mirror_record_path(&copy)).unwrap();
    assert!(record.contains("adopted true"), "record was {record:?}");

    // The real config changes after adoption. Without the marker this fell
    // through to the refresh path and silently discarded the edit.
    let updated = "[http]\n\tproxy = http://proxy:8080\n";
    std::fs::write(home.join(".gitconfig"), updated).unwrap();
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);

    // Deleting the copy is still the documented way to follow the real
    // config again.
    std::fs::remove_file(&copy).unwrap();
    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), updated);
}

#[test]
fn pi_git_config_keeps_an_edit_when_the_ledger_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(home.join(".gitconfig"), "[http]\n\tproxy = http://proxy:3128\n").unwrap();
    let copy = pi_home.join(".gitconfig");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let edited = "[user]\n\tname = Real Person\n";
    std::fs::write(&copy, edited).unwrap();
    std::fs::write(mirror_record_path(&copy), [0xff, 0xfe, 0x00]).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
    let record = std::fs::read_to_string(mirror_record_path(&copy)).unwrap();
    assert!(record.contains("adopted true"), "record was {record:?}");
}

#[test]
fn pi_git_config_refreshes_an_old_copy_that_the_real_file_outgrew() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    for path in [&home, &profile, &pi_home] {
        std::fs::create_dir_all(path).unwrap();
    }
    // A mirror from an earlier launch, untouched in the sandbox, while the
    // user changed the real config afterwards.
    let copy = pi_home.join(".gitconfig");
    std::fs::write(&copy, "[user]\n\tname = Real Person\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let updated = "[http]\n\tproxy = http://proxy:8080\n[user]\n\tname = Real Person\n";
    std::fs::write(home.join(".gitconfig"), updated).unwrap();

    let _guard = EnvGuard::set(&[
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    mirror_git_config(&pi_home);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), updated);
}

#[test]
fn pi_without_a_gitconfig_creates_no_identity_or_empty_config() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = dir.path().join("profile");
    let pi_home = dir.path().join("pi-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(&pi_home).unwrap();

    let _guard = EnvGuard::set(&[
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
        ("HOME", Some(home.as_os_str())),
        ("USERPROFILE", Some(profile.as_os_str())),
    ]);

    assert!(git_identity_env().is_empty());
    mirror_git_config(&pi_home);
    assert!(
        !pi_home.join(".gitconfig").exists(),
        "a missing user config must not produce an empty file"
    );
}

fn write_global_pi_config(source: &Path) {
    std::fs::create_dir_all(source).unwrap();
    std::fs::write(source.join("auth.json"), r#"{"global":{"apiKey":"key"}}"#).unwrap();
    std::fs::write(
        source.join("models.json"),
        r#"{"providers":{"global":{"apiKey":"key","models":[{"id":"m1"}]}}}"#,
    )
    .unwrap();
    std::fs::write(
        source.join("models-store.json"),
        r#"{"providers":{"global":{}}}"#,
    )
    .unwrap();
    std::fs::write(
        source.join("settings.json"),
        r#"{"defaultProvider":"global","defaultModel":"m1","packages":["npm:extension"]}"#,
    )
    .unwrap();
}

#[test]
fn pi_first_launch_imports_the_global_config() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("global").join(".pi").join("agent");
    let agent_dir = dir.path().join("pi-home").join(".pi").join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    write_global_pi_config(&source);

    mirror_pi_config(&source, &agent_dir);

    for name in ["auth.json", "models.json", "models-store.json"] {
        assert_eq!(
            std::fs::read_to_string(agent_dir.join(name)).unwrap(),
            std::fs::read_to_string(source.join(name)).unwrap(),
            "{name} was not imported"
        );
        assert!(mirror_record_path(&agent_dir.join(name)).is_file());
    }
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(agent_dir.join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["defaultProvider"], "global");
    assert_eq!(settings["defaultModel"], "m1");
    assert!(settings.get("packages").is_none());
    assert!(mirror_record_path(&agent_dir.join("settings.json")).is_file());
}

#[test]
fn pi_an_in_app_model_change_survives_later_launches() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("global").join(".pi").join("agent");
    let agent_dir = dir.path().join("pi-home").join(".pi").join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    write_global_pi_config(&source);
    mirror_pi_config(&source, &agent_dir);

    let edited_settings = r#"{"defaultProvider":"global","defaultModel":"m2"}"#;
    let edited_models = r#"{"providers":{"custom":{"apiKey":"key","models":[{"id":"m2"}]}}}"#;
    std::fs::write(agent_dir.join("settings.json"), edited_settings).unwrap();
    std::fs::write(agent_dir.join("models.json"), edited_models).unwrap();
    std::fs::write(
        source.join("settings.json"),
        r#"{"defaultProvider":"other","defaultModel":"m3"}"#,
    )
    .unwrap();
    std::fs::write(
        source.join("models.json"),
        r#"{"providers":{"other":{"apiKey":"key","models":[{"id":"m3"}]}}}"#,
    )
    .unwrap();

    mirror_pi_config(&source, &agent_dir);
    mirror_pi_config(&source, &agent_dir);

    assert_eq!(
        std::fs::read_to_string(agent_dir.join("settings.json")).unwrap(),
        edited_settings
    );
    assert_eq!(
        std::fs::read_to_string(agent_dir.join("models.json")).unwrap(),
        edited_models
    );
}

#[test]
fn pi_an_explicit_resync_refreshes_edited_copies() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("global").join(".pi").join("agent");
    let agent_dir = dir.path().join("pi-home").join(".pi").join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    write_global_pi_config(&source);
    mirror_pi_config(&source, &agent_dir);
    std::fs::write(
        agent_dir.join("settings.json"),
        r#"{"defaultProvider":"global","defaultModel":"m2"}"#,
    )
    .unwrap();
    std::fs::write(
        source.join("settings.json"),
        r#"{"defaultProvider":"other","defaultModel":"m3","packages":["npm:x"]}"#,
    )
    .unwrap();

    let refreshed = force_mirror_pi_config(&source, &agent_dir).unwrap();

    assert_eq!(refreshed, 4);
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(agent_dir.join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["defaultProvider"], "other");
    assert_eq!(settings["defaultModel"], "m3");
    assert!(settings.get("packages").is_none());

    mirror_pi_config(&source, &agent_dir);
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(agent_dir.join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["defaultModel"], "m3");
}

#[test]
fn unchanged_pi_addendum_is_not_rewritten_on_launch() {
    let directory = tempfile::tempdir().unwrap();
    write_pi_addendum(directory.path());
    let path = pi_addendum_path(directory.path());
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    write_pi_addendum(directory.path());
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before
    );
}

#[test]
fn pi_resync_with_invalid_global_config_keeps_all_working_copies() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("global");
    let agent_dir = directory.path().join("sandbox");
    std::fs::create_dir_all(&agent_dir).unwrap();
    write_global_pi_config(&source);
    mirror_pi_config(&source, &agent_dir);

    let files: Vec<_> = [
        "auth.json",
        "models.json",
        "models-store.json",
        "settings.json",
    ]
    .into_iter()
    .flat_map(|name| {
        let copy = agent_dir.join(name);
        [mirror_record_path(&copy), copy]
    })
    .map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    })
    .collect();
    std::fs::write(source.join("auth.json"), r#"{"new":{"apiKey":"changed"}}"#).unwrap();
    for name in [
        "settings.json",
        "models.json",
        "models-store.json",
        "auth.json",
    ] {
        let invalid = source.join(name);
        let valid_bytes = std::fs::read(&invalid).unwrap();
        std::fs::write(&invalid, b"{ malformed").unwrap();
        assert!(force_mirror_pi_config(&source, &agent_dir).is_err());
        for (path, bytes) in &files {
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
        std::fs::write(invalid, valid_bytes).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn pi_home_permissions_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("pi-home").join(".pi").join("agent");
    std::fs::create_dir_all(&nested).unwrap();
    let file = nested.join("auth.json");
    std::fs::write(&file, "{}").unwrap();

    restrict_to_owner(&nested).unwrap();
    restrict_to_owner(&file).unwrap();

    let dir_mode = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
    let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "session transcripts would be world-readable");
    assert_eq!(file_mode, 0o600, "credentials would be world-readable");
}

#[test]
fn permission_response_allows_under_full_access() {
    let params = json!({
        "options": [
            { "optionId": "reject", "kind": "reject_once" },
            { "optionId": "allow", "kind": "allow_once" }
        ]
    });
    let response = permission_response(true, &params);
    assert_eq!(response["outcome"]["optionId"], "allow");
}

#[test]
fn permission_response_rejects_a_denied_request() {
    let params = json!({
        "options": [
            { "optionId": "allow", "kind": "allow_once" },
            { "optionId": "reject", "kind": "reject_once" }
        ]
    });
    let response = permission_response(false, &params);
    assert_eq!(response["outcome"]["optionId"], "reject");
}

#[test]
fn permission_response_never_grants_persistent_or_unknown_options() {
    let params = json!({"options": [
        {"optionId": "persistent", "kind": "allow_always"},
        {"optionId": "unknown", "kind": "anything"}
    ]});
    assert_eq!(
        permission_response(true, &params)["outcome"]["outcome"],
        "cancelled"
    );
    assert_eq!(
        permission_response(false, &params)["outcome"]["outcome"],
        "cancelled"
    );
}

fn test_request(cwd: &Path) -> RunRequest {
    serde_json::from_value(json!({"cwd": cwd.to_string_lossy(), "prompt": "test"})).unwrap()
}

#[tokio::test]
async fn image_attachments_are_sent_only_when_agent_supports_them() {
    let directory = tempfile::tempdir().unwrap();
    let image = directory.path().join("test.png");
    std::fs::write(&image, b"\x89PNG\r\n").unwrap();
    let mut request = test_request(directory.path());
    request
        .attachments
        .push(image.to_string_lossy().into_owned());
    assert!(prompt_blocks(&request, &json!({})).await.is_err());
    let init = json!({"agentCapabilities": {"promptCapabilities": {"image": true}}});
    let blocks = prompt_blocks(&request, &init).await.unwrap();
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(blocks[1]["data"], "iVBORw0K");
}

#[test]
fn pi_config_options_skip_legacy_model_id_but_keep_selected_effort() {
    assert_eq!(
        pi_config_options(Some("pi"), Some(ReasoningLevel::Medium)).collect::<Vec<_>>(),
        [(PI_THINKING_CONFIG_ID, "medium")]
    );
    assert_eq!(
        pi_config_options(Some("provider/model"), None).collect::<Vec<_>>(),
        [(PI_MODEL_CONFIG_ID, "provider/model")]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn acp_run_routes_permissions_and_preserves_final_updates_without_replay() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("fake-acp");
    // A burst of updates is followed immediately by the response. The harness
    // must retain the final delta even if it observes the response first.
    std::fs::write(&executable, r#"#!/bin/sh
set -eu
read -r line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read -r line
case "$line" in *session/load*) ;; *) exit 31 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old-history"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"help","description":"Help"}]}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}'
read -r line
case "$line" in *session/prompt*) ;; *) exit 32 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":"approval","method":"session/request_permission","params":{"toolCall":{"kind":"execute","title":"Run test","rawInput":{"command":"echo test"}},"options":[{"optionId":"grant","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]}}'
read -r line
case "$line" in *grant*) ;; *) exit 33 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"first"}}}}' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"last"}}}}' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut harness = AcpHarness::deepseek().with_executable(executable);
    harness.preset.data_dir_flag = None;
    let mut request = test_request(directory.path());
    request.resume = Some("saved-session".into());
    let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
    let asked_by_agent = asked.clone();
    let (_steering_tx, steering) = mpsc::channel(1);
    let (_permission_tx, permission) = tokio::sync::watch::channel(PermissionMode::Ask);
    let controls = crate::RunControls {
        request_input: Box::new(move |questions| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let answers = questions
                .iter()
                .map(|question| UserInputAnswer {
                    question_id: question.id.clone(),
                    labels: vec![crate::PERMISSION_ALLOW.into()],
                })
                .collect();
            asked_by_agent.lock().unwrap().extend(questions);
            tx.send(answers).unwrap();
            rx
        }),
        steering,
        interrupt: crate::CancellationToken::new(),
        permission,
    };
    let stream = harness.run(request, controls).await.unwrap();
    let events = tokio::time::timeout(Duration::from_secs(15), stream.collect::<Vec<_>>())
        .await
        .unwrap()
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(events.iter().any(|event| matches!(event, AgentEvent::AvailableCommands { commands } if commands.iter().any(|command| command.name == "help"))));
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "firstlast");
    assert!(
        matches!(events.last(), Some(AgentEvent::Done {status: DoneStatus::Completed, session_id: Some(id), ..}) if id == "saved-session")
    );
    let questions = asked.lock().unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].question, "Run `echo test`?");
}

#[test]
fn configured_pi_provider_does_not_probe_the_local_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let models = json!({"remote": {"apiKey":"test", "models":[{"id":"selected"}]}});
    std::fs::write(directory.path().join("models.json"), models.to_string()).unwrap();
    let settings = directory.path().join("settings.json");
    ensure_local_pi_provider_with(directory.path(), &settings, || {
        panic!("unneeded gateway probe")
    })
    .unwrap();
    assert_eq!(read_json(&settings).unwrap()["defaultModel"], "selected");
    assert_eq!(
        read_json(&directory.path().join("models.json")).unwrap(),
        models
    );
}

#[test]
fn maps_an_execute_tool_call() {
    let update = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "t1",
        "title": "Run tests",
        "kind": "execute",
        "rawInput": { "command": "cargo test" }
    });
    assert_eq!(
        map_tool_call(&update),
        ToolCall::Exec {
            command: "cargo test".into()
        }
    );
}

#[test]
fn mirrored_settings_drop_global_extensions() {
    let source = json!({
        "defaultProvider": "magpie",
        "defaultModel": "auto/deepseek-v4.1-flash",
        "packages": ["npm:pi-extension"],
        "enabledModels": ["pi"]
    });
    let settings = isolated_pi_settings(&source);
    assert_eq!(settings["defaultProvider"], "magpie");
    assert_eq!(settings["defaultModel"], "auto/deepseek-v4.1-flash");
    assert!(settings.get("packages").is_none());
    assert!(settings.get("enabledModels").is_none());
}

#[test]
fn credentialed_provider_check_prefers_local_gateway_and_skips_empty_keys() {
    let models = json!({
        "providers": {
            "remote": { "apiKey": "", "models": [{ "id": "remote-model" }] },
            "other": { "apiKey": "secret", "models": [{ "id": "other-model" }] },
            "magpie": { "apiKey": "magpie", "models": [{ "id": "local-model" }] }
        }
    });
    assert_eq!(
        first_credentialed_provider(&models),
        Some(("magpie".to_owned(), Some("local-model".to_owned())))
    );
}

#[test]
fn credentialed_provider_check_ignores_providers_without_keys() {
    let models = json!({
        "providers": {
            "remote": { "models": [{ "id": "remote-model" }] }
        }
    });
    assert_eq!(first_credentialed_provider(&models), None);
    assert_eq!(first_credentialed_provider(&json!({})), None);
}

#[test]
fn unreachable_local_gateway_is_not_seeded_into_pi_config() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let settings_path = dir.path().join("settings.json");
    ensure_local_pi_provider_with(dir.path(), &settings_path, || false)
        .expect("unreachable gateway is not an error");
    assert!(
        !dir.path().join("models.json").exists(),
        "no provider is written when the gateway is not there"
    );
    assert!(
        !settings_path.exists(),
        "settings are left untouched when the gateway is not there"
    );
}

#[test]
fn reachable_local_gateway_is_seeded_as_last_resort() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let settings_path = dir.path().join("settings.json");
    ensure_local_pi_provider_with(dir.path(), &settings_path, || true)
        .expect("seeding the local gateway");
    let models: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("models.json")).expect("models written"),
    )
    .expect("models parse");
    assert!(models["providers"][LOCAL_PROVIDER_ID].is_object());
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(&settings_path).expect("settings written"),
    )
    .expect("settings parse");
    assert_eq!(settings["defaultProvider"], LOCAL_PROVIDER_ID);
    assert_eq!(settings["defaultModel"], PI_DEFAULT_MODEL);
}

#[test]
fn content_text_reads_blocks() {
    let content = json!([{ "type": "text", "text": "hello " }, { "type": "text", "text": "world" }]);
    assert_eq!(content_text(Some(&content)).as_deref(), Some("hello world"));
}

#[test]
fn addendum_leads_with_its_version_marker() {
    assert_eq!(
        pi_addendum(7).lines().next(),
        Some("<!-- wu:pi-addendum:v7 -->")
    );
}

#[test]
fn addendum_tells_pi_where_project_context_lives() {
    let text = pi_addendum(PI_ADDENDUM_VERSION);
    for needle in [
        "Wu (wuIDE)",
        "working directory is the project root",
        "`AGENTS.md`",
        "`repo_map`",
        "`diagnostics`",
        "`search`",
        "`GOPATH=$HOME/go`",
        "winget",
        "`--location`",
        "Reply in the language the user writes in",
    ] {
        assert!(text.contains(needle), "addendum lost {needle:?}");
    }
    // A file shared by every project must not carry an absolute path.
    assert!(!text.contains('\\'), "addendum must not embed platform paths");
}

#[test]
fn addendum_path_sits_in_the_agent_dir() {
    let agent_dir = Path::new("pi-home").join(".pi").join("agent");
    assert_eq!(
        pi_addendum_path(&agent_dir),
        agent_dir.join("APPEND_SYSTEM.md")
    );
}

#[test]
fn writing_the_addendum_twice_leaves_a_single_copy() {
    let dir = tempfile::tempdir().unwrap();
    write_pi_addendum(dir.path());
    write_pi_addendum(dir.path());

    let written = std::fs::read_to_string(pi_addendum_path(dir.path())).unwrap();
    assert_eq!(written, pi_addendum(PI_ADDENDUM_VERSION));
    assert_eq!(written.matches("<!-- wu:pi-addendum:").count(), 1);
}

#[test]
fn writing_the_addendum_keeps_the_users_agents_md() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "user rules\n").unwrap();

    write_pi_addendum(dir.path());

    assert_eq!(
        std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
        "user rules\n"
    );
}

fn server_entry() -> Value {
    pi_mcp_server_entry(
        Path::new("agents"),
        Path::new("agents/node"),
        Path::new("pi-home/.pi/agent"),
    )
}

#[test]
fn mcp_entry_exposes_tools_directly() {
    let entry = server_entry();
    let script = pi_mcp_server_script(Path::new("agents"));
    // Pi's default exposure is `codemode`, which hides the tools from the model.
    assert_eq!(entry["exposure"], "direct");
    assert_eq!(entry["command"], "agents/node");
    assert_eq!(entry["args"][0].as_str(), script.to_str());
    assert_eq!(entry["env"]["PI_CODING_AGENT_DIR"], "pi-home/.pi/agent");
}

#[test]
fn mcp_config_keeps_the_servers_the_user_configured() {
    let existing = r#"{
  "mcpServers": {
"github": { "url": "https://example.com/mcp", "exposure": "deferred" }
  }
}"#;
    let merged = merge_mcp_config(Some(existing), server_entry()).unwrap();
    let config: Value = serde_json::from_str(&merged).unwrap();

    assert_eq!(
        config["mcpServers"]["github"]["url"],
        "https://example.com/mcp"
    );
    assert_eq!(config["mcpServers"]["github"]["exposure"], "deferred");
    assert_eq!(config["mcpServers"]["wu"]["exposure"], "direct");
}

#[test]
fn mcp_config_creates_the_file_when_there_is_none() {
    let merged = merge_mcp_config(None, server_entry()).unwrap();
    let config: Value = serde_json::from_str(&merged).unwrap();
    assert_eq!(config["mcpServers"]["wu"]["exposure"], "direct");
}

#[test]
fn mcp_config_replaces_only_wus_entry() {
    let existing = r#"{"mcpServers":{"wu":{"exposure":"codemode"},"other":{"command":"x"}}}"#;
    let merged = merge_mcp_config(Some(existing), server_entry()).unwrap();
    let config: Value = serde_json::from_str(&merged).unwrap();

    assert_eq!(config["mcpServers"]["wu"]["exposure"], "direct");
    assert_eq!(config["mcpServers"]["other"]["command"], "x");
}

#[test]
fn mcp_config_is_left_alone_when_it_cannot_be_parsed() {
    // Overwriting would silently delete every server the user configured.
    assert!(merge_mcp_config(Some("{ not json"), server_entry()).is_none());
    assert!(merge_mcp_config(Some("[]"), server_entry()).is_none());
    assert!(merge_mcp_config(Some(r#"{"mcpServers":[]}"#), server_entry()).is_none());
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the MCP server is a separate Node process"
)]
fn bundled_mcp_server_lists_its_tools_and_survives_a_missing_snapshot() {
    use std::io::{Read as _, Write as _};

    let agents = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates directory")
        .join("wu/resources/agents");
    let script = agents.join("mcp/wu-repo-map/server.js");
    assert!(script.is_file(), "the bundled MCP server is missing");

    let bundled = agents.join(if cfg!(windows) { "node.exe" } else { "node" });
    let node = if bundled.is_file() {
        bundled
    } else {
        PathBuf::from("node")
    };

    let empty_home = tempfile::tempdir().unwrap();
    let mut child = match std::process::Command::new(&node)
        .arg(&script)
        .env("PI_CODING_AGENT_DIR", empty_home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skipping the MCP server test: cannot run {node:?}: {error}");
            return;
        }
    };

    let mut stdin = child.stdin.take().unwrap();
    for request in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "repo_map", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "diagnostics", "arguments": {}}}),
    ] {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);

    let mut stdout = String::new();
    child.stdout.take().unwrap().read_to_string(&mut stdout).unwrap();
    child.wait().unwrap();

    let responses: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();

    let tools = responses
        .iter()
        .find(|response| response["id"] == 2)
        .expect("tools/list answered")["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(tools, ["repo_map", "symbols", "diagnostics", "search"]);

    // No snapshot in a fresh agent directory: the model must be told what to
    // do, not handed a protocol error it cannot act on.
    let missing = responses
        .iter()
        .find(|response| response["id"] == 3)
        .expect("tools/call answered");
    assert!(missing.get("error").is_none(), "a missing snapshot is not a failure");
    let text = missing["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Repository Map panel"), "unhelpful message: {text}");

    let missing = responses
        .iter()
        .find(|response| response["id"] == 4)
        .expect("diagnostics answered");
    assert!(missing.get("error").is_none(), "a missing snapshot is not a failure");
    let text = missing["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Problems panel"), "unhelpful message: {text}");
}

#[test]
fn a_checkout_supplies_the_agent_runtime_a_dev_build_lacks() {
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join("crates/wu/resources/agents");
    std::fs::create_dir_all(agents.join("node_modules")).unwrap();
    let exe_dir = root.path().join("target/release-fast");
    std::fs::create_dir_all(&exe_dir).unwrap();

    // `cargo build` puts the executable in `target/` with no `agents` beside
    // it; the checkout above it is what makes Pi available again.
    let found = checkout_agent_dirs(&[exe_dir, root.path().to_path_buf()]);
    assert_eq!(found.first(), Some(&agents));
    assert_eq!(found.iter().filter(|dir| *dir == &agents).count(), 1);

    let plain = tempfile::tempdir().unwrap();
    let nested = plain.path().join("target/release-fast");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(
        !checkout_agent_dirs(&[nested])
            .iter()
            .any(|dir| dir.starts_with(plain.path())),
        "a tree without a checkout layout must not supply agents"
    );
}

#[test]
fn a_projects_checkout_supplies_the_runtime_a_copied_exe_lacks() {
    let project = tempfile::tempdir().unwrap();
    let agents = project.path().join("crates/wu/resources/agents");
    std::fs::create_dir_all(agents.join("node_modules")).unwrap();
    let nested = project.path().join("crates/wu/src");
    std::fs::create_dir_all(&nested).unwrap();

    // The executable sits in a folder with nothing beside it, which is what
    // copying it out of a release produces; only the session's project can
    // still reach the runtime.
    let dirs = bundled_dirs(&[nested]);
    assert!(
        dirs.contains(&agents),
        "the project the session works in must be searched: {dirs:?}"
    );
}

#[test]
fn a_missing_agent_error_names_the_folders_it_checked() {
    let dirs = [
        PathBuf::from("C:/app/agents"),
        PathBuf::from("C:/project/crates/wu/resources/agents"),
    ];
    let error = HarnessError::agent_missing(
        HarnessId::Pi,
        &searched("node_modules/pi-acp/dist/index.js", &dirs),
    );

    let message = error.to_string();
    for needle in [
        "node_modules/pi-acp/dist/index.js",
        "C:/app/agents",
        "C:/project/crates/wu/resources/agents",
    ] {
        assert!(message.contains(needle), "{message}");
    }
}

#[test]
fn the_first_launch_resolved_for_a_harness_sticks() {
    let launch = |program: &str| Launch {
        program: program.into(),
        args: Vec::new(),
        agent_dir: PathBuf::from("agents"),
        path_prepend: Vec::new(),
    };

    // No other test resolves DeepSeek, so the process-wide cache starts
    // empty for it. A later resolution from another folder must not replace
    // a runtime the session already started.
    remember_launch(HarnessId::Dsh, &launch("first"));
    remember_launch(HarnessId::Dsh, &launch("second"));

    let remembered = remembered_launch(HarnessId::Dsh).expect("the launch is kept");
    assert_eq!(remembered.program, PathBuf::from("first"));
}
