//! LDoDNS 插件清单发现、启停与动态库加载。
//!
//! 插件目录采用 Winc 的清单约定：每个插件一个目录，目录内放 `plugin.json`。
//! 只有 `plugins_enabled` 打开且对应插件在 `plugins_active` 中启用时才会加载 DLL。

#![allow(missing_docs)]
#![allow(unsafe_code)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::field_reassign_with_default,
    clippy::useless_conversion,
    clippy::permissions_set_readonly_false,
    clippy::ptr_arg,
    clippy::manual_dangling_ptr,
    clippy::too_many_arguments,
    clippy::doc_markdown,
    dead_code
)]

use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use ldodns_core::config::{AppConfig, PluginRelayConfig};

/// 当前插件 ABI 版本。
pub const PLUGIN_API_VERSION: u32 = 1;
/// 内置 GitHub 下载加速插件标识。
pub const GITHUB_PLUGIN_ID: &str = "github-acceleration";

/// 插件目录中的 `plugin.json` 清单。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub experimental: bool,
    pub api: u32,
    pub library: String,
}

/// 插件导出的本地加速配置。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AccelerationProfile {
    #[serde(default)]
    pub proxy_domains: Vec<String>,
    #[serde(default)]
    pub hosts_domains: Vec<String>,
    #[serde(default)]
    pub certificate_domains: Vec<String>,
    #[serde(default)]
    pub optional_ech_domains: Vec<String>,
    #[serde(default)]
    pub relay: Option<PluginRelayConfig>,
}

/// 已发现但尚未加载 DLL 的插件。
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub folder: PathBuf,
    pub library_path: PathBuf,
}

/// 返回插件根目录。
///
/// 优先使用 `LDODNS_PLUGINS_DIR`，便于开发和测试；否则读取可执行文件同级的 `plugins`。
pub fn plugins_root() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LDODNS_PLUGINS_DIR")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(|parent| parent.join("plugins"))
}

/// 按默认根目录发现已安装插件。只读取清单，不加载任何 DLL。
pub fn discover_default() -> Vec<InstalledPlugin> {
    plugins_root()
        .map(|root| discover(&root))
        .unwrap_or_default()
}

/// 扫描插件目录并读取有效清单。只读取 `plugin.json`，不加载 DLL。
pub fn discover(root: &Path) -> Vec<InstalledPlugin> {
    let mut plugins = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return plugins;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        if !folder.is_dir() {
            continue;
        }
        let Ok(manifest) = read_manifest(&folder) else {
            continue;
        };
        let library_path = folder.join(&manifest.library);
        plugins.push(InstalledPlugin {
            manifest,
            folder,
            library_path,
        });
    }
    plugins.sort_by(|left, right| left.manifest.name.cmp(&right.manifest.name));
    plugins
}

/// 某个插件当前是否处于启用状态。
pub fn is_enabled(config: &AppConfig, plugin_id: &str) -> bool {
    config.plugins_enabled
        && config
            .plugins_active
            .get(plugin_id)
            .copied()
            .unwrap_or(false)
}

/// 加载插件 DLL 并读取其导出的加速配置。
pub fn load_profile(plugin: &InstalledPlugin) -> Result<AccelerationProfile> {
    if plugin.manifest.api != PLUGIN_API_VERSION {
        bail!(
            "插件 {} 的 ABI 版本为 {}，当前仅支持 {}",
            plugin.manifest.name,
            plugin.manifest.api,
            PLUGIN_API_VERSION
        );
    }
    let library = PluginLibrary::load(&plugin.library_path)
        .with_context(|| format!("加载插件 {}", plugin.manifest.name))?;
    let abi_version: extern "C" fn() -> u32 = library
        .symbol(b"ldodns_plugin_abi_version\0")
        .context("读取插件 ABI 版本")?;
    let actual_abi = abi_version();
    if actual_abi != PLUGIN_API_VERSION {
        bail!(
            "插件 {} 的 ABI 版本为 {}，当前仅支持 {}",
            plugin.manifest.name,
            actual_abi,
            PLUGIN_API_VERSION
        );
    }
    let profile_fn: extern "C" fn() -> *const std::ffi::c_char = library
        .symbol(b"ldodns_plugin_profile_json\0")
        .context("读取插件配置导出")?;
    let pointer = profile_fn();
    if pointer.is_null() {
        bail!("插件 {} 返回了空配置", plugin.manifest.name);
    }
    let text = unsafe { CStr::from_ptr(pointer) }
        .to_str()
        .context("插件配置不是有效的 UTF-8")?;
    let profile: AccelerationProfile = serde_json::from_str(text)
        .with_context(|| format!("解析插件 {} 的配置失败", plugin.manifest.name))?;
    Ok(profile)
}

/// 仅验证插件能否加载，用于设置页切换前的即时检查。
pub fn probe_profile(plugin: &InstalledPlugin) -> Result<AccelerationProfile> {
    load_profile(plugin)
}

/// 将已启用插件的域名和 TLS 策略合并进运行时配置。
///
/// 未开启插件模块或没有启用插件时不会扫描 DLL，也不会触发动态库加载。
pub fn apply_enabled(config: &mut AppConfig, root: &Path) -> Result<Vec<String>> {
    if !config.plugins_enabled {
        return Ok(Vec::new());
    }

    let plugins = discover(root);
    let active_ids: Vec<String> = config
        .plugins_active
        .iter()
        .filter(|(_, active)| **active)
        .map(|(id, _)| id.clone())
        .collect();
    let mut loaded = Vec::new();

    for plugin_id in active_ids {
        let Some(plugin) = plugins
            .iter()
            .find(|plugin| plugin.manifest.id == plugin_id)
        else {
            bail!("已启用插件 {plugin_id}，但未找到有效插件目录或清单");
        };
        let profile = load_profile(plugin).with_context(|| format!("加载插件 {plugin_id} 失败"))?;
        append_unique(&mut config.proxy_domains, &profile.proxy_domains);
        append_unique(&mut config.hosts_domains, &profile.hosts_domains);
        append_unique(
            &mut config.certificate_domains,
            &profile.certificate_domains,
        );
        append_unique(
            &mut config.plugin_optional_ech_domains,
            &profile.optional_ech_domains,
        );
        if let Some(relay) = profile.relay {
            merge_relay(config, relay).with_context(|| format!("合并插件 {plugin_id} 的中继配置"))?;
        }
        loaded.push(format!(
            "{} {}",
            plugin.manifest.name, plugin.manifest.version
        ));
    }

    Ok(loaded)
}

/// 使用默认可执行文件目录应用已启用插件。
pub fn apply_enabled_default(config: &mut AppConfig) -> Result<Vec<String>> {
    let root = plugins_root().unwrap_or_else(|| PathBuf::from("plugins"));
    apply_enabled(config, &root)
}

fn merge_relay(config: &mut AppConfig, relay: PluginRelayConfig) -> Result<()> {
    if relay.prefix.trim().is_empty() {
        bail!("插件中继配置缺少 prefix");
    }
    if let Some(existing) = &mut config.plugin_relay {
        if existing.prefix.trim() != relay.prefix.trim() {
            bail!(
                "插件中继前缀冲突：{} 与 {}",
                existing.prefix,
                relay.prefix
            );
        }
        append_unique(&mut existing.hosts, &relay.hosts);
        append_unique(&mut existing.path_hosts, &relay.path_hosts);
        append_unique(&mut existing.path_contains, &relay.path_contains);
    } else {
        config.plugin_relay = Some(relay);
    }
    Ok(())
}

fn append_unique(target: &mut Vec<String>, items: &[String]) {
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !target.iter().any(|existing| existing == trimmed) {
            target.push(trimmed.to_string());
        }
    }
}

fn read_manifest(folder: &Path) -> Result<PluginManifest> {
    let path = folder.join("plugin.json");
    let text =
        fs::read_to_string(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&text)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    if manifest.id.trim().is_empty() {
        bail!("plugin id must not be empty");
    }
    if manifest.name.trim().is_empty() {
        bail!("plugin name must not be empty");
    }
    if manifest.version.trim().is_empty() {
        bail!("plugin version must not be empty");
    }
    if manifest.library.is_empty()
        || manifest.library.contains('/')
        || manifest.library.contains('\\')
        || manifest.library == ".."
        || manifest.library == "."
    {
        bail!("plugin library must be a file name in the plugin folder");
    }
    Ok(manifest)
}

#[cfg(windows)]
struct PluginLibrary {
    module: windows_sys::Win32::Foundation::HMODULE,
}

#[cfg(windows)]
impl PluginLibrary {
    fn load(path: &Path) -> Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            bail!("LoadLibraryW failed for {}", path.display());
        }
        Ok(Self { module })
    }

    fn symbol<T: Copy>(&self, name: &[u8]) -> Result<T> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

        let Some(symbol) = (unsafe { GetProcAddress(self.module, name.as_ptr()) }) else {
            bail!(
                "missing plugin export {}",
                String::from_utf8_lossy(name).trim_end_matches('\0')
            );
        };
        Ok(unsafe { std::mem::transmute_copy(&symbol) })
    }
}

#[cfg(windows)]
impl Drop for PluginLibrary {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::FreeLibrary;

        unsafe {
            FreeLibrary(self.module);
        }
    }
}

#[cfg(not(windows))]
struct PluginLibrary;

#[cfg(not(windows))]
impl PluginLibrary {
    fn load(_path: &Path) -> Result<Self> {
        bail!("native plugins are only supported on Windows");
    }

    fn symbol<T: Copy>(&self, _name: &[u8]) -> Result<T> {
        bail!("native plugins are only supported on Windows");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_root(name: &str) -> PathBuf {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ldodns-plugin-{name}-{id}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_plugin(root: &Path, id: &str, library: &str) -> PathBuf {
        let folder = root.join(id);
        fs::create_dir_all(&folder).unwrap();
        let manifest = PluginManifest {
            id: id.to_string(),
            name: "测试插件".to_string(),
            version: "1.0.0".to_string(),
            description: String::new(),
            experimental: true,
            api: PLUGIN_API_VERSION,
            library: library.to_string(),
        };
        fs::write(
            folder.join("plugin.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        folder
    }

    #[test]
    fn discovers_manifest_without_loading_library() {
        let root = temp_root("discover");
        let folder = write_plugin(&root, "demo", "missing.dll");
        let plugins = discover(&root);

        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].manifest.id, "demo");
        assert_eq!(plugins[0].folder, folder);
        assert!(plugins[0].library_path.ends_with("missing.dll"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn disabled_plugins_are_not_loaded_or_merged() {
        let root = temp_root("disabled");
        write_plugin(&root, "demo", "missing.dll");
        let mut config = AppConfig::default();
        config.hosts_domains.clear();
        let before = config.hosts_domains.clone();

        let loaded = apply_enabled(&mut config, &root).unwrap();

        assert!(loaded.is_empty());
        assert_eq!(config.hosts_domains, before);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn enabled_plugin_with_missing_library_fails_clearly() {
        let root = temp_root("enabled-missing");
        write_plugin(&root, "demo", "missing.dll");
        let mut config = AppConfig::default();
        config.plugins_enabled = true;
        config.plugins_active.insert("demo".to_string(), true);

        let error = apply_enabled(&mut config, &root).unwrap_err();

        assert!(format!("{error:#}").contains("demo"));
        let _ = fs::remove_dir_all(root);
    }
}
