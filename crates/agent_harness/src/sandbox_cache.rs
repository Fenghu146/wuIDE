use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Directories rebuilt from scratch on demand. The allowlist is deliberately
/// narrow: `.pi`, `.gitconfig` and WinGet installs are not caches.
const CACHE_DIRECTORIES: [&str; 8] = [
    ".cargo/git",
    ".cargo/registry",
    ".cargo/target",
    ".rustup/downloads",
    ".rustup/toolchains",
    ".npm",
    ".cache",
    "go/pkg/mod",
];

#[derive(Clone, Copy, Debug, Default)]
pub struct CacheUsage {
    pub bytes: u64,
    pub directory_count: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CacheClearResult {
    pub freed_bytes: u64,
    pub directory_count: usize,
}

pub fn agent_cache_usage() -> io::Result<CacheUsage> {
    let sandbox_home = paths::agents_data_dir().join("pi-home");
    cache_usage_in(&sandbox_home)
}

pub fn clear_agent_caches() -> io::Result<CacheClearResult> {
    let sandbox_home = paths::agents_data_dir().join("pi-home");
    clear_caches_in(&sandbox_home)
}

fn cache_usage_in(sandbox_home: &Path) -> io::Result<CacheUsage> {
    let mut usage = CacheUsage::default();
    for cache_path in safe_cache_paths(sandbox_home) {
        let metadata = match fs::symlink_metadata(&cache_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        usage.bytes = usage.bytes.saturating_add(directory_size(&cache_path)?);
        usage.directory_count += 1;
    }
    Ok(usage)
}

fn clear_caches_in(sandbox_home: &Path) -> io::Result<CacheClearResult> {
    let mut result = CacheClearResult::default();
    for cache_path in safe_cache_paths(sandbox_home) {
        let metadata = match fs::symlink_metadata(&cache_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        // A symlink can point outside the sandbox, so it is never followed or removed.
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let bytes = directory_size(&cache_path)?;
        fs::remove_dir_all(&cache_path)?;
        result.freed_bytes = result.freed_bytes.saturating_add(bytes);
        result.directory_count += 1;
    }
    Ok(result)
}

fn directory_size(directory: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            total = total.saturating_add(directory_size(&entry.path())?);
        } else {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}

fn safe_cache_paths(sandbox_home: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    CACHE_DIRECTORIES
        .iter()
        .map(|relative| sandbox_home.join(relative))
        .filter(|candidate| is_safe_cache_path(sandbox_home, candidate))
}

fn is_safe_cache_path(sandbox_home: &Path, candidate: &Path) -> bool {
    let Ok(relative) = candidate.strip_prefix(sandbox_home) else {
        return false;
    };
    let components = relative.components().collect::<Vec<_>>();
    if components.is_empty()
        || components
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
        || components
            .iter()
            .any(|component| component.as_os_str() == ".pi")
    {
        return false;
    }
    CACHE_DIRECTORIES
        .iter()
        .any(|safe_directory| Path::new(safe_directory) == relative)
}

pub fn format_cache_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024. && unit + 1 < units.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_cache_directories_are_safe_to_delete() {
        let sandbox_home = Path::new("data/agents/pi-home");
        let safe_paths = safe_cache_paths(sandbox_home).collect::<Vec<_>>();
        assert_eq!(
            safe_paths,
            vec![
                sandbox_home.join(".cargo/git"),
                sandbox_home.join(".cargo/registry"),
                sandbox_home.join(".cargo/target"),
                sandbox_home.join(".rustup/downloads"),
                sandbox_home.join(".rustup/toolchains"),
                sandbox_home.join(".npm"),
                sandbox_home.join(".cache"),
                sandbox_home.join("go/pkg/mod"),
            ]
        );
        assert!(!is_safe_cache_path(sandbox_home, sandbox_home));
        assert!(!is_safe_cache_path(
            sandbox_home,
            &sandbox_home.join(".pi/agent/auth.json")
        ));
        assert!(!is_safe_cache_path(
            sandbox_home,
            &sandbox_home.join(".pi/agent/sessions")
        ));
        assert!(!is_safe_cache_path(
            sandbox_home,
            &sandbox_home.join(".gitconfig")
        ));
        assert!(!is_safe_cache_path(
            sandbox_home,
            &sandbox_home.join("AppData/Local/Microsoft/WinGet/Packages")
        ));
        assert!(!is_safe_cache_path(
            sandbox_home,
            &sandbox_home.join(".cargo/../.pi")
        ));
        assert!(!is_safe_cache_path(
            Path::new("somewhere/else"),
            &sandbox_home.join(".cargo/git")
        ));
    }

    #[test]
    fn clearing_caches_keeps_pi_data_and_git_config() -> io::Result<()> {
        let temporary_directory = tempfile::tempdir()?;
        let sandbox_home = temporary_directory.path().join("pi-home");
        let pi_agent = sandbox_home.join(".pi/agent");
        fs::create_dir_all(&pi_agent)?;
        fs::write(pi_agent.join("auth.json"), "token")?;
        fs::write(sandbox_home.join(".gitconfig"), "[user]\n")?;
        let registry = sandbox_home.join(".cargo/registry/cache");
        fs::create_dir_all(&registry)?;
        fs::write(registry.join("crate.crate"), "cached bytes")?;

        let result = clear_caches_in(&sandbox_home)?;
        assert_eq!(result.directory_count, 1);
        assert_eq!(result.freed_bytes, 12);
        assert!(!registry.exists());
        assert_eq!(
            fs::read_to_string(pi_agent.join("auth.json"))?,
            "token"
        );
        assert_eq!(
            fs::read_to_string(sandbox_home.join(".gitconfig"))?,
            "[user]\n"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cache_is_not_followed() -> io::Result<()> {
        let temporary_directory = tempfile::tempdir()?;
        let sandbox_home = temporary_directory.path().join("pi-home");
        let outside = temporary_directory.path().join("outside");
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("keep.txt"), "keep")?;
        fs::create_dir_all(&sandbox_home)?;
        std::os::unix::fs::symlink(&outside, sandbox_home.join(".npm"))?;

        let result = clear_caches_in(&sandbox_home)?;
        assert_eq!(result.directory_count, 0);
        assert_eq!(fs::read_to_string(outside.join("keep.txt"))?, "keep");
        Ok(())
    }

    #[test]
    fn cache_size_uses_readable_units() {
        assert_eq!(format_cache_size(512), "512 B");
        assert_eq!(format_cache_size(2048), "2.0 KB");
        assert_eq!(format_cache_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }
}
