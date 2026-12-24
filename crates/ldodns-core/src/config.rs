use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const DEFAULT_APP_CONFIG: &str = include_str!("../../../assets/defaults/ldodns.toml");
pub const CONFIG_SCHEMA_VERSION: &str = "1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_listen_host")]
    pub listen_host: String,
    #[serde(default = "default_hosts_ip")]
    pub hosts_ip: String,
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    #[serde(default = "default_https_port")]
    pub https_port: u16,
    #[serde(default = "default_upstream")]
    pub upstream: String,
    #[serde(default = "default_fake_sni")]
    pub fake_sni: Option<String>,
    #[serde(default = "default_doh_endpoints")]
    pub doh_endpoints: Vec<String>,
    #[serde(default = "default_managed_prefer_ipv6")]
    pub managed_prefer_ipv6: bool,
    #[serde(default)]
    pub dns_hosts: BTreeMap<String, String>,
    #[serde(default)]
    pub edge_node: Option<String>,
    #[serde(default = "default_proxy_domains")]
    pub proxy_domains: Vec<String>,
    #[serde(default)]
    pub hosts_domains: Vec<String>,
    #[serde(default = "default_certificate_domains")]
    pub certificate_domains: Vec<String>,
    #[serde(default = "default_ca_common_name")]
    pub ca_common_name: String,
    #[serde(default = "default_server_common_name")]
    pub server_common_name: String,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_update_accelerate")]
    pub update_accelerate: bool,
    /// 是否启用插件模块；默认关闭，关闭时不扫描也不加载插件 DLL。
    #[serde(default)]
    pub plugins_enabled: bool,
    /// 各插件是否启用，按插件标识保存。
    #[serde(default)]
    pub plugins_active: BTreeMap<String, bool>,
    /// 由已启用插件在运行时合并进来的“允许无 ECH”域名，不落盘。
    #[serde(skip)]
    pub plugin_optional_ech_domains: Vec<String>,
    /// 由已启用插件在运行时合并进来的上游中继规则，不落盘。
    #[serde(skip)]
    pub plugin_relay: Option<PluginRelayConfig>,
}

/// 插件提供的上游中继规则。
///
/// `hosts` 中的域名始终经中继访问；`path_hosts` 中的域名仅在路径命中
/// `path_contains` 时经中继访问，其余路径仍直连 GitHub。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginRelayConfig {
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub path_hosts: Vec<String>,
    #[serde(default)]
    pub path_contains: Vec<String>,
}

fn default_theme() -> String {
    "light".to_string()
}

fn default_update_accelerate() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        default_app_config()
    }
}

fn default_fake_sni() -> Option<String> {
    Some("www.cloudflare.com".to_string())
}

fn default_listen_host() -> String {
    default_app_config().listen_host
}

fn default_hosts_ip() -> String {
    default_app_config().hosts_ip
}

fn default_http_port() -> u16 {
    default_app_config().http_port
}

fn default_https_port() -> u16 {
    default_app_config().https_port
}

fn default_upstream() -> String {
    default_app_config().upstream
}

fn default_doh_endpoints() -> Vec<String> {
    default_app_config().doh_endpoints
}

fn default_managed_prefer_ipv6() -> bool {
    false
}

fn default_proxy_domains() -> Vec<String> {
    default_app_config().proxy_domains
}

fn default_certificate_domains() -> Vec<String> {
    default_app_config().certificate_domains
}

fn default_ca_common_name() -> String {
    default_app_config().ca_common_name
}

fn default_server_common_name() -> String {
    default_app_config().server_common_name
}

fn default_app_config() -> AppConfig {
    toml::from_str(DEFAULT_APP_CONFIG).expect("assets/defaults/ldodns.toml must be valid TOML")
}

fn sibling_path(config_path: &Path, suffix: &str) -> PathBuf {
    let mut name = config_path
        .file_name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| OsString::from("ldodns.toml"));
    name.push(suffix);
    config_path
        .parent()
        .map(|parent| parent.join(&name))
        .unwrap_or_else(|| PathBuf::from(&name))
}

fn version_marker_path(config_path: &Path) -> PathBuf {
    sibling_path(config_path, ".version")
}

fn backup_config_path(config_path: &Path) -> PathBuf {
    sibling_path(config_path, ".bak")
}

fn read_version_marker(marker_path: &Path) -> Option<String> {
    fs::read_to_string(marker_path)
        .ok()
        .map(|value| value.trim().to_string())
}

fn write_version_marker(marker_path: &Path) -> Result<()> {
    fs::write(marker_path, CONFIG_SCHEMA_VERSION)
        .with_context(|| format!("failed to write {}", marker_path.display()))
}

fn marker_matches_current_version(marker_path: &Path) -> bool {
    matches!(read_version_marker(marker_path), Some(value) if value == CONFIG_SCHEMA_VERSION)
}

impl AppConfig {
    /// Ensure a schema marker exists without overwriting an existing config.
    pub fn migrate_config_if_needed(path: &Path) -> Result<bool> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let marker_path = version_marker_path(path);
        if path.exists() && marker_matches_current_version(&marker_path) {
            return Ok(false);
        }
        if path.exists() {
            write_version_marker(&marker_path)?;
            return Ok(false);
        }
        fs::write(path, DEFAULT_APP_CONFIG)
            .with_context(|| format!("failed to write config {}", path.display()))?;
        write_version_marker(&marker_path)?;
        Ok(true)
    }

    /// Load the config, creating defaults only when the file does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let marker_path = version_marker_path(path);
        if !path.exists() {
            fs::write(path, DEFAULT_APP_CONFIG)
                .with_context(|| format!("failed to write config {}", path.display()))?;
            write_version_marker(&marker_path)?;
            return Ok(default_app_config());
        }
        let content = fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let config = toml::from_str::<AppConfig>(&content)
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        if !marker_matches_current_version(&marker_path) {
            write_version_marker(&marker_path)?;
        }
        Ok(config)
    }

    pub fn save_default(path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        if !path.exists() {
            fs::write(path, DEFAULT_APP_CONFIG)
                .with_context(|| format!("failed to write config {}", path.display()))?;
            write_version_marker(&version_marker_path(path))?;
        }
        Ok(())
    }

    pub fn matches_proxy_host(&self, host: &str) -> bool {
        matches_domain_patterns(&self.proxy_domains, host)
    }

    /// 插件域名是否允许在没有 ECH 配置时回退普通 TLS。
    pub fn allows_optional_ech(&self, host: &str) -> bool {
        matches_domain_patterns(&self.plugin_optional_ech_domains, host)
    }

    /// 将请求映射为插件配置的上游中继地址。
    pub fn relay_target_url(&self, host: &str, path_and_query: &str) -> Option<String> {
        self.plugin_relay
            .as_ref()
            .and_then(|relay| relay.target_url(host, path_and_query))
    }

    pub fn find_dns_host_override(&self, host: &str) -> Option<&str> {
        let candidate = host.to_ascii_lowercase();

        if let Some(target) = self.dns_hosts.get(&candidate) {
            return Some(target.as_str());
        }

        self.dns_hosts
            .iter()
            .filter_map(|(pattern, target)| {
                let pattern = pattern.to_ascii_lowercase();
                let suffix = pattern.strip_prefix("*.")?;
                candidate
                    .ends_with(&format!(".{suffix}"))
                    .then_some((suffix.len(), target.as_str()))
            })
            .max_by_key(|(suffix_len, _)| *suffix_len)
            .map(|(_, target)| target)
    }

    pub fn hosts_domains(&self) -> &[String] {
        if self.hosts_domains.is_empty() {
            &self.proxy_domains
        } else {
            &self.hosts_domains
        }
    }

    pub fn edge_node_override(&self) -> Option<&str> {
        self.edge_node
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

impl PluginRelayConfig {
    /// 根据请求 Host 与路径决定是否走中继，返回完整中继 URL。
    pub fn target_url(&self, host: &str, path_and_query: &str) -> Option<String> {
        let prefix = self.prefix.trim().trim_end_matches('/');
        if prefix.is_empty() {
            return None;
        }

        let relay_all = matches_domain_patterns(&self.hosts, host);
        let relay_path = if relay_all {
            true
        } else if matches_domain_patterns(&self.path_hosts, host) {
            let path = path_and_query.split('?').next().unwrap_or(path_and_query);
            self.path_contains
                .iter()
                .any(|fragment| !fragment.is_empty() && path.contains(fragment))
        } else {
            false
        };

        relay_path.then(|| format!("{prefix}/https://{host}{path_and_query}"))
    }
}

fn matches_domain_patterns(patterns: &[String], host: &str) -> bool {
    let candidate = host.to_ascii_lowercase();
    patterns.iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        if let Some(suffix) = pattern.strip_prefix("*.") {
            return candidate.ends_with(&format!(".{suffix}"));
        }
        candidate == pattern
    })
}

#[cfg(test)]
mod tests {
    use super::{
        AppConfig, CONFIG_SCHEMA_VERSION, DEFAULT_APP_CONFIG, PluginRelayConfig, backup_config_path,
        version_marker_path,
    };
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn load_or_create_preserves_manual_loopback_override() {
        let root = create_test_dir("preserve-manual-loopback");
        let config_path = root.join("ldodns.toml");
        let customized = DEFAULT_APP_CONFIG.replace("127.211.73.84", "127.0.0.1");
        std::fs::write(&config_path, customized).unwrap();
        write_current_version_marker(&config_path);

        let config = AppConfig::load_or_create(&config_path).unwrap();

        assert_eq!(config.listen_host, "127.0.0.1");
        assert_eq!(config.hosts_ip, "127.0.0.1");
        assert!(!backup_config_path(&config_path).exists());

        cleanup_test_dir(&root);
    }

    #[test]
    fn load_or_create_does_not_restore_removed_default_entries() {
        let root = create_test_dir("preserve-custom-lists");
        let config_path = root.join("ldodns.toml");
        let customized = r#"
listen_host = "127.0.0.1"
hosts_ip = "127.0.0.1"
http_port = 8080
https_port = 8443
upstream = "https://linux.do"
fake_sni = "www.cloudflare.com"
doh_endpoints = ["https://1.1.1.1/dns-query"]
managed_prefer_ipv6 = false
dns_hosts = {}
proxy_domains = ["linux.do"]
hosts_domains = ["linux.do"]
certificate_domains = ["linux.do"]
ca_common_name = "LDoDNS Root CA"
server_common_name = "linux.do"
"#;
        std::fs::write(&config_path, customized).unwrap();
        write_current_version_marker(&config_path);

        let config = AppConfig::load_or_create(&config_path).unwrap();
        let reloaded = std::fs::read_to_string(&config_path).unwrap();

        assert_eq!(config.proxy_domains, vec!["linux.do"]);
        assert_eq!(config.hosts_domains, vec!["linux.do"]);
        assert_eq!(config.certificate_domains, vec!["linux.do"]);
        assert_eq!(config.doh_endpoints, vec!["https://1.1.1.1/dns-query"]);
        assert_eq!(reloaded, customized);
        assert!(!backup_config_path(&config_path).exists());

        cleanup_test_dir(&root);
    }

    #[test]
    fn load_or_create_uses_defaults_for_missing_fields_without_rewriting() {
        let root = create_test_dir("missing-fields");
        let config_path = root.join("ldodns.toml");
        let customized = r#"
listen_host = "127.0.0.1"
hosts_ip = "127.0.0.1"
upstream = "https://linux.do"
doh_endpoints = ["https://1.1.1.1/dns-query"]
proxy_domains = ["linux.do"]
hosts_domains = ["linux.do"]
certificate_domains = ["linux.do"]
ca_common_name = "LDoDNS Root CA"
server_common_name = "linux.do"
"#;
        std::fs::write(&config_path, customized).unwrap();
        write_current_version_marker(&config_path);

        let config = AppConfig::load_or_create(&config_path).unwrap();
        let reloaded = std::fs::read_to_string(&config_path).unwrap();

        assert_eq!(config.listen_host, "127.0.0.1");
        assert_eq!(config.hosts_ip, "127.0.0.1");
        assert_eq!(config.http_port, 80);
        assert_eq!(config.https_port, 443);
        assert_eq!(config.fake_sni, Some("www.cloudflare.com".to_string()));
        assert!(config.update_accelerate);
        assert_eq!(reloaded, customized);

        cleanup_test_dir(&root);
    }

    #[test]
    fn load_or_create_preserves_config_on_version_mismatch() {
        let root = create_test_dir("upgrade-overwrite");
        let config_path = root.join("ldodns.toml");
        let existing = r#"
listen_host = "127.0.0.1"
hosts_ip = "127.0.0.1"
upstream = "https://linux.do"
doh_endpoints = ["https://example.test/dns-query"]
proxy_domains = ["linux.do"]
hosts_domains = ["linux.do"]
certificate_domains = ["linux.do"]
ca_common_name = "LDoDNS Root CA"
server_common_name = "linux.do"
"#;
        std::fs::write(&config_path, existing).unwrap();
        std::fs::write(version_marker_path(&config_path), "0.0.0-old").unwrap();

        let config = AppConfig::load_or_create(&config_path).unwrap();
        let on_disk = std::fs::read_to_string(&config_path).unwrap();
        let marker = std::fs::read_to_string(version_marker_path(&config_path)).unwrap();

        assert_eq!(on_disk, existing);
        assert_eq!(marker, CONFIG_SCHEMA_VERSION);
        assert_eq!(config.listen_host, "127.0.0.1");
        assert_eq!(config.hosts_ip, "127.0.0.1");

        cleanup_test_dir(&root);
    }

    #[test]
    fn load_or_create_preserves_config_when_marker_is_missing() {
        let root = create_test_dir("upgrade-no-marker");
        let config_path = root.join("ldodns.toml");
        let existing = "listen_host = \"127.0.0.1\"\n";
        std::fs::write(&config_path, existing).unwrap();

        let config = AppConfig::load_or_create(&config_path).unwrap();

        let on_disk = std::fs::read_to_string(&config_path).unwrap();
        let marker = std::fs::read_to_string(version_marker_path(&config_path)).unwrap();
        assert_eq!(on_disk, existing);
        assert_eq!(marker, CONFIG_SCHEMA_VERSION);
        assert_eq!(config.listen_host, "127.0.0.1");
        assert!(!backup_config_path(&config_path).exists());

        cleanup_test_dir(&root);
    }
    #[test]
    fn optional_ech_domains_match_exact_and_wildcard() {
        let mut config = AppConfig::default();
        config.plugin_optional_ech_domains = vec![
            "github.com".to_string(),
            "*.githubusercontent.com".to_string(),
        ];

        assert!(config.allows_optional_ech("github.com"));
        assert!(config.allows_optional_ech("raw.githubusercontent.com"));
        assert!(!config.allows_optional_ech("linux.do"));
    }

    #[test]
    fn plugin_relay_rewrites_only_configured_hosts_and_paths() {
        let mut config = AppConfig::default();
        config.plugin_relay = Some(PluginRelayConfig {
            prefix: "https://gh-proxy.com/".to_string(),
            hosts: vec!["raw.githubusercontent.com".to_string()],
            path_hosts: vec!["github.com".to_string()],
            path_contains: vec![
                "/releases/download/".to_string(),
                "/info/refs".to_string(),
                "/git-upload-pack".to_string(),
            ],
        });

        assert_eq!(
            config.relay_target_url(
                "raw.githubusercontent.com",
                "/github/gitignore/main/Rust.gitignore"
            ),
            Some(
                "https://gh-proxy.com/https://raw.githubusercontent.com/github/gitignore/main/Rust.gitignore"
                    .to_string()
            )
        );
        assert_eq!(
            config.relay_target_url("github.com", "/cli/cli/releases/download/v1/gh.msi"),
            Some("https://gh-proxy.com/https://github.com/cli/cli/releases/download/v1/gh.msi".to_string())
        );
        assert_eq!(
            config.relay_target_url("github.com", "/octocat/Hello-World.git/info/refs"),
            Some(
                "https://gh-proxy.com/https://github.com/octocat/Hello-World.git/info/refs"
                    .to_string()
            )
        );
        assert_eq!(
            config.relay_target_url("github.com", "/octocat/Hello-World.git/git-upload-pack"),
            Some(
                "https://gh-proxy.com/https://github.com/octocat/Hello-World.git/git-upload-pack"
                    .to_string()
            )
        );
        assert_eq!(
            config.relay_target_url("github.com", "/octocat/Hello-World.git/git-receive-pack"),
            None
        );
        assert_eq!(
            config.relay_target_url("github.com", "/cli/cli"),
            None
        );
        assert_eq!(config.relay_target_url("linux.do", "/"), None);
    }

    #[test]
    fn load_or_create_writes_marker_on_fresh_install() {
        let root = create_test_dir("fresh-install");
        let config_path = root.join("ldodns.toml");

        let _ = AppConfig::load_or_create(&config_path).unwrap();

        let marker = std::fs::read_to_string(version_marker_path(&config_path)).unwrap();
        assert_eq!(marker, CONFIG_SCHEMA_VERSION);
        assert!(!backup_config_path(&config_path).exists());

        cleanup_test_dir(&root);
    }

    fn write_current_version_marker(config_path: &Path) {
        std::fs::write(version_marker_path(config_path), CONFIG_SCHEMA_VERSION).unwrap();
    }

    fn create_test_dir(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        path.push(format!("ldodns-config-{name}-{id}"));
        if path.exists() {
            let _ = std::fs::remove_dir_all(&path);
        }
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn cleanup_test_dir(path: &std::path::Path) {
        if path.exists() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}
