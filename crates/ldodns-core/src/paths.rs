//! Application data and runtime path resolution.
//!
//! Installed builds keep shared data in `%ProgramData%\LDoDNS`; explicit
//! `--config` overrides keep the sibling `data/` rule.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use ldodns_platform::sync_user_ownership;

/// Resolved paths used by the config, daemon, GUI and updater.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_path: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub cert_dir: PathBuf,
    pub update_dir: PathBuf,
    pub state_path: PathBuf,
    pub pid_path: PathBuf,
    pub ui_lease_path: PathBuf,
    pub ui_window_path: PathBuf,
    pub runtime_log_path: PathBuf,
    pub hosts_backup_path: PathBuf,
    pub hosts_backup_meta_path: PathBuf,
}

impl AppPaths {
    /// Resolve paths, honoring an explicit config file override.
    pub fn resolve(config_override: Option<PathBuf>) -> Result<Self> {
        let (default_config_dir, default_data_dir) = default_app_dirs()?;
        let default_config_path = default_config_dir.join("ldodns.toml");
        let has_config_override = config_override.is_some();
        let config_path = config_override.unwrap_or(default_config_path.clone());
        let config_dir = config_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow!("invalid config path {}", config_path.display()))?;

        let is_explicit_override = has_config_override && config_path != default_config_path;
        let data_dir = if is_explicit_override {
            if config_dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("config"))
            {
                config_dir
                    .parent()
                    .map(|root| root.join("data"))
                    .unwrap_or_else(|| default_data_dir.clone())
            } else {
                config_dir.clone()
            }
        } else {
            default_data_dir
        };
        let runtime_dir = data_dir.join("runtime");
        let cert_dir = data_dir.join("certs");
        let update_dir = data_dir.join("update");
        let state_path = runtime_dir.join("service-state.json");
        let pid_path = runtime_dir.join("ldodns.pid");
        let ui_lease_path = runtime_dir.join("ui-lease.json");
        let ui_window_path = runtime_dir.join("ui-window.json");
        let runtime_log_path = runtime_dir.join("operations.log");
        let hosts_backup_path = runtime_dir.join("hosts.backup");
        let hosts_backup_meta_path = runtime_dir.join("hosts.backup.json");

        Ok(Self {
            config_path,
            config_dir,
            data_dir,
            runtime_dir,
            cert_dir,
            update_dir,
            state_path,
            pid_path,
            ui_lease_path,
            ui_window_path,
            runtime_log_path,
            hosts_backup_path,
            hosts_backup_meta_path,
        })
    }

    /// Create the shared directory layout.
    pub fn ensure_layout(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)
            .with_context(|| format!("failed to create {}", self.config_dir.display()))?;
        fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("failed to create {}", self.data_dir.display()))?;
        fs::create_dir_all(&self.runtime_dir)
            .with_context(|| format!("failed to create {}", self.runtime_dir.display()))?;
        fs::create_dir_all(&self.cert_dir)
            .with_context(|| format!("failed to create {}", self.cert_dir.display()))?;
        fs::create_dir_all(&self.update_dir)
            .with_context(|| format!("failed to create {}", self.update_dir.display()))?;
        sync_user_ownership(&self.config_dir)?;
        sync_user_ownership(&self.data_dir)?;
        Ok(())
    }
}

/// Strip the Windows verbatim prefix from a canonical path.
///
/// `std::fs::canonicalize` returns `\\?\C:\...` on Windows, which breaks
/// command lines passed to NSIS, `schtasks` and shortcuts. This helper keeps
/// ordinary drive-letter paths in their display form.
///
/// # Errors
///
/// Returns an error when the path cannot be canonicalized.
#[allow(clippy::disallowed_methods)]
pub fn canonicalize(path: &Path) -> Result<PathBuf> {
    let resolved = fs::canonicalize(path)
        .with_context(|| format!("failed to canonicalize {}", path.display()))?;
    Ok(strip_verbatim_prefix(resolved))
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

fn default_app_dirs() -> Result<(PathBuf, PathBuf)> {
    let root = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("LDoDNS");
    Ok((root.clone(), root))
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim_prefix;
    use std::path::PathBuf;

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\ProgramData\LDoDNS")),
            PathBuf::from(r"C:\ProgramData\LDoDNS")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\LDoDNS")),
            PathBuf::from(r"\\server\share\LDoDNS")
        );
    }
}
