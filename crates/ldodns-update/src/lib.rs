#![allow(missing_docs)]
//! Application updates using a Sparkle appcast feed.
//!
//! The feed and public key are injected at build time, normally by
//! `release/common/config.mjs`. Both must exist before updates are enabled.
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

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Appcast file fetched from the configured update base URL.
pub const FEED_FILE: &str = "appcast-windows.xml";
/// Written by the PowerShell updater when automatic installation fails.
pub const INSTALL_FAILURE_FILE: &str = "install-result.json";
const MARKER_FILE: &str = "ldodns-installation";
const FEED_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(1800);
/// GitHub 资源加速前缀：appcast 与安装包优先经此下载，失败后回退直连 GitHub。
const GITHUB_PROXY_PREFIX: &str = "https://gh-proxy.com/";

/// 给 GitHub 资源地址加上加速前缀；已带前缀或非 GitHub 地址保持原样。
fn github_proxy_url(url: &str) -> String {
    if url.starts_with(GITHUB_PROXY_PREFIX) {
        return url.to_owned();
    }
    let is_github = [
        "https://github.com/",
        "http://github.com/",
        "https://raw.githubusercontent.com/",
        "https://objects.githubusercontent.com/",
    ]
    .iter()
    .any(|prefix| url.starts_with(prefix));
    if is_github {
        format!("{GITHUB_PROXY_PREFIX}{url}")
    } else {
        url.to_owned()
    }
}

/// 优先加速地址，附加直连地址作为回退；关闭加速时只保留原地址。
fn candidate_urls(url: &str, accelerate: bool) -> Vec<String> {
    let accelerated = if accelerate {
        github_proxy_url(url)
    } else {
        url.to_owned()
    };
    if accelerated == url {
        vec![url.to_owned()]
    } else {
        vec![accelerated, url.to_owned()]
    }
}

/// 自动安装失败时由更新脚本写入供下次启动显示的结果。
#[derive(Debug, Clone)]
pub struct InstallFailure {
    pub error: String,
    pub downloaded: Downloaded,
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallFailureRecord {
    error: String,
    version: String,
    setup: PathBuf,
    sha256: String,
}

/// One verified update candidate from the appcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub version: String,
    pub url: String,
    pub length: u64,
    pub signature: [u8; 64],
}

/// A downloaded and verified installer.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub path: PathBuf,
    pub version: String,
    pub sha256: [u8; 32],
}

fn configured_channels() -> String {
    // 仅接受编译期注入，禁止运行时环境变量改写更新通道，避免提权进程被注入更新源。
    option_env!("LDODNS_UPDATE_CHANNELS")
        .map(str::to_owned)
        .unwrap_or_default()
}

fn configured_key() -> Option<VerifyingKey> {
    // 同理：公钥只来自编译期，防止低权限用户通过环境变量替换验签公钥。
    let raw = option_env!("LDODNS_UPDATE_PUBLIC_KEY")?;
    decode_public_key(raw.trim())
}

fn decode_public_key(encoded: &str) -> Option<VerifyingKey> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let key_bytes: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&key_bytes).ok()
}

/// Whether this build has both an update channel and a public key.
pub fn enabled() -> bool {
    !feed_url().is_empty() && configured_key().is_some()
}

fn feed_url() -> String {
    for entry in configured_channels().split(',') {
        if let Some((channel, url)) = entry.trim().split_once('=')
            && channel.trim() == "stable"
        {
            return format!("{}/{FEED_FILE}", url.trim().trim_end_matches('/'));
        }
    }
    String::new()
}

/// Whether the executable sits next to an NSIS installation marker.
pub fn is_installed() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(MARKER_FILE)))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|value| value.trim() == "nsis")
}

/// Check the feed for a version newer than the running version.
pub fn check_latest(accelerate: bool) -> Result<Option<Item>> {
    if !enabled() || !is_installed() {
        return Ok(None);
    }
    let url = feed_url();
    let key = configured_key().ok_or_else(|| anyhow!("missing update public key"))?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(FEED_TIMEOUT)
        .build()
        .context("failed to build update HTTP client")?;
    let mut errors = Vec::new();
    for candidate in candidate_urls(&url, accelerate) {
        match fetch_feed(&client, &candidate, &key) {
            Ok(item) => {
                let Some(item) = item else {
                    return Ok(None);
                };
                return if version_newer(&item.version, ldodns_version::VERSION.trim()) {
                    Ok(Some(item))
                } else {
                    Ok(None)
                };
            }
            Err(err) => errors.push(format!("{err:#}")),
        }
    }
    Err(anyhow!(errors.join("；")))
}

fn fetch_feed(
    client: &reqwest::blocking::Client,
    url: &str,
    key: &VerifyingKey,
) -> Result<Option<Item>> {
    let response = client
        .get(url)
        .send()
        .with_context(|| format!("failed to fetch {url}"))?
        .error_for_status()
        .with_context(|| format!("update feed returned an error: {url}"))?;
    let xml = response.text().context("failed to read update feed")?;
    verify_feed(&xml, key)?;
    parse_feed(&xml)
}

/// Verify the Sparkle signature block appended to the appcast.
///
/// # Errors
///
/// Returns an error when the signature block is missing or invalid.
pub fn verify_feed(xml: &str, key: &VerifyingKey) -> Result<()> {
    let marker = "<!-- sparkle-signatures:";
    let at = xml
        .rfind(marker)
        .ok_or_else(|| anyhow!("feed has no signature block"))?;
    let block = &xml[at..];
    let length = block
        .lines()
        .find_map(|line| line.strip_prefix("length: "))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or_else(|| anyhow!("feed signature block has no length"))?;
    let encoded = block
        .lines()
        .find_map(|line| line.strip_prefix("edSignature: "))
        .ok_or_else(|| anyhow!("feed signature block has no signature"))?;
    if length > at || length > xml.len() {
        bail!("feed signature length is out of range");
    }
    let signature = decode_signature(encoded.trim())?;
    key.verify_strict(&xml.as_bytes()[..length], &signature)
        .map_err(|_| anyhow!("feed signature verification failed"))
}

fn decode_signature(encoded: &str) -> Result<Signature> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .context("update signature is not valid base64")?;
    let bytes: [u8; 64] = bytes
        .try_into()
        .map_err(|_| anyhow!("update signature has invalid length"))?;
    Ok(Signature::from_bytes(&bytes))
}

/// Parse the newest item from a Sparkle appcast.
pub fn parse_feed(xml: &str) -> Result<Option<Item>> {
    let Some(item_start) = xml.find("<item>") else {
        return Ok(None);
    };
    let item_end = xml[item_start..]
        .find("</item>")
        .map(|offset| item_start + offset)
        .ok_or_else(|| anyhow!("feed item is not closed"))?;
    let block = &xml[item_start..item_end];
    let version = tag_text(block, "sparkle:shortVersionString")
        .or_else(|| tag_text(block, "sparkle:version"))
        .ok_or_else(|| anyhow!("feed item has no version"))?;
    let enclosure_start = block
        .find("<enclosure")
        .ok_or_else(|| anyhow!("feed item has no enclosure"))?;
    let enclosure_end = block[enclosure_start..]
        .find("/>")
        .map(|offset| enclosure_start + offset)
        .ok_or_else(|| anyhow!("feed enclosure is not closed"))?;
    let enclosure = &block[enclosure_start..enclosure_end];
    let url = attribute(enclosure, "url").ok_or_else(|| anyhow!("feed enclosure has no url"))?;
    let length = attribute(enclosure, "length")
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| anyhow!("feed enclosure has no valid length"))?;
    let signature = attribute(enclosure, "sparkle:edSignature")
        .ok_or_else(|| anyhow!("feed enclosure has no signature"))?;
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .context("feed item signature is not valid base64")?;
    let signature: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| anyhow!("feed item signature has invalid length"))?;
    Ok(Some(Item {
        version,
        url,
        length,
        signature,
    }))
}

fn tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim().to_string())
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].to_string())
}

/// Compare dotted versions, treating non-numeric suffixes as older.
pub fn version_newer(candidate: &str, current: &str) -> bool {
    compare_versions(candidate, current) == std::cmp::Ordering::Greater
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |value: &str| -> Vec<u64> {
        value
            .trim()
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect()
    };
    let a = parse(a);
    let b = parse(b);
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        if left != right {
            return left.cmp(&right);
        }
    }
    std::cmp::Ordering::Equal
}

/// Download an update into `update_dir`, verifying length, Ed25519 signature
/// and SHA-256 before returning.
///
/// # Errors
///
/// Returns an error when the download or any verification fails.
pub fn download(item: &Item, update_dir: &Path, accelerate: bool) -> Result<Downloaded> {
    download_with_progress(item, update_dir, accelerate, |_| {})
}

/// Download an update and report percentage changes to `progress`.
///
/// # Errors
///
/// Returns an error when the download or any verification fails.
pub fn download_with_progress(
    item: &Item,
    update_dir: &Path,
    accelerate: bool,
    mut progress: impl FnMut(u8),
) -> Result<Downloaded> {
    std::fs::create_dir_all(update_dir)
        .with_context(|| format!("failed to create {}", update_dir.display()))?;
    let name = format!("LDoDNS-{}-windows-x64-setup.exe", item.version);
    let path = update_dir.join(&name);
    let tmp = path.with_extension("exe.part");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .context("failed to build download client")?;
    let key = configured_key().ok_or_else(|| anyhow!("missing update public key"))?;
    let mut errors = Vec::new();
    for candidate in candidate_urls(&item.url, accelerate) {
        let _ = std::fs::remove_file(&tmp);
        match download_candidate(&client, &candidate, item, &tmp, &path, &key, &mut progress) {
            Ok(sha256) => {
                progress(100);
                return Ok(Downloaded {
                    path,
                    version: item.version.clone(),
                    sha256,
                });
            }
            Err(err) => errors.push(format!("{err:#}")),
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(anyhow!(errors.join("；")))
}

#[allow(clippy::too_many_arguments)]
fn download_candidate(
    client: &reqwest::blocking::Client,
    url: &str,
    item: &Item,
    tmp: &Path,
    path: &Path,
    key: &VerifyingKey,
    progress: &mut dyn FnMut(u8),
) -> Result<[u8; 32]> {
    let mut response = client
        .get(url)
        .send()
        .with_context(|| format!("failed to download {url}"))?
        .error_for_status()
        .context("update download returned an error")?;
    let mut file =
        File::create(tmp).with_context(|| format!("failed to create {}", tmp.display()))?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut last_percent = 0u8;
    let mut buffer = [0u8; 64 * 1024];
    progress(0);
    loop {
        let read = response
            .read(&mut buffer)
            .context("failed to read download")?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        if item.length > 0 {
            let percent = ((u128::from(total) * 100) / u128::from(item.length)).min(100) as u8;
            if percent != last_percent {
                last_percent = percent;
                progress(percent);
            }
        }
    }
    file.flush().context("failed to flush download")?;
    drop(file);
    if total != item.length {
        bail!(
            "downloaded package size {total} does not match expected {}",
            item.length
        );
    }
    let bytes = std::fs::read(tmp).with_context(|| format!("failed to read {}", tmp.display()))?;
    let signature = Signature::from_bytes(&item.signature);
    if key.verify_strict(&bytes, &signature).is_err() {
        bail!("downloaded package signature verification failed");
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(tmp, path)
        .with_context(|| format!("failed to move download to {}", path.display()))?;
    Ok(digest)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Launch the detached PowerShell updater after the GUI has called `helper_stop`
/// and is about to quit. `relaunch` controls whether the new version starts with
/// `--autostart`.
///
/// # Errors
///
/// Returns an error when PowerShell cannot be started.
pub fn launch_installer(downloaded: &Downloaded, relaunch: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().context("failed to locate current executable")?;
    if let Some(dir) = downloaded.path.parent() {
        clear_install_failure(dir);
    }
    let script = include_str!("installer/update.ps1");
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("LDODNS_UPDATE_PARENT", std::process::id().to_string())
        .env("LDODNS_UPDATE_SETUP", &downloaded.path)
        .env("LDODNS_UPDATE_VERSION", &downloaded.version)
        .env("LDODNS_UPDATE_EXE", &exe)
        .env("LDODNS_UPDATE_RELAUNCH", if relaunch { "1" } else { "0" })
        .env("LDODNS_UPDATE_SHA256", hex(&downloaded.sha256))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command.spawn().context("failed to launch update script")?;
    Ok(())
}

/// Read and remove the failure record written by the updater script.
pub fn take_install_failure(update_dir: &Path) -> Option<InstallFailure> {
    let path = update_dir.join(INSTALL_FAILURE_FILE);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let record: InstallFailureRecord = serde_json::from_str(&text).ok()?;
    let sha256 = parse_hex_sha256(&record.sha256)?;
    let downloaded = Downloaded {
        path: record.setup,
        version: record.version,
        sha256,
    };
    Some(InstallFailure {
        error: record.error,
        downloaded,
    })
}

fn parse_hex_sha256(value: &str) -> Option<[u8; 32]> {
    let value = value.trim();
    if value.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&value[start..start + 2], 16).ok()?;
    }
    Some(out)
}

fn clear_install_failure(update_dir: &Path) {
    let _ = std::fs::remove_file(update_dir.join(INSTALL_FAILURE_FILE));
}

/// Remove old installers after a successful update, keeping only the current
/// version if one is still referenced.
/// Remove interrupted downloads and setup packages older than the running version.
/// Packages newer than the running version are kept so a failed auto-update can still be installed manually.
pub fn cleanup_old_packages(update_dir: &Path, current_version: &str) {
    let Ok(entries) = std::fs::read_dir(update_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "part") {
            let _ = std::fs::remove_file(path);
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(version) = name
            .strip_prefix("LDoDNS-")
            .and_then(|rest| rest.strip_suffix("-windows-x64-setup.exe"))
        else {
            continue;
        };
        // 启动时清理缓存：删除不高于当前版本的安装包，仅保留比当前版本更新、
        // 可能等待用户手动安装的包。
        if compare_versions(version, current_version) != std::cmp::Ordering::Greater {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{candidate_urls, compare_versions, parse_feed, verify_feed, version_newer};
    use base64::Engine as _;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn accelerates_github_urls_and_falls_back_to_direct() {
        let direct = "https://github.com/chencn/LDoDNS/releases/download/v1/a.exe";
        assert_eq!(
            candidate_urls(direct, true),
            vec![format!("https://gh-proxy.com/{direct}"), direct.to_string()]
        );
        assert_eq!(candidate_urls(direct, false), vec![direct.to_string()]);
        let other = "https://example.com/a.exe";
        assert_eq!(candidate_urls(other, true), vec![other.to_string()]);
        let already = format!("https://gh-proxy.com/{direct}");
        assert_eq!(candidate_urls(&already, true), vec![already]);
    }

    #[test]
    fn compares_versions() {
        assert!(version_newer("1.0.1", "1.0.0"));
        assert!(!version_newer("1.0.0", "1.0.1"));
        assert_eq!(compare_versions("1.2", "1.2.0"), std::cmp::Ordering::Equal);
    }

    #[test]
    fn verifies_signed_feed_and_rejects_tampering() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let xml = r#"<rss><channel><item><sparkle:shortVersionString>1.0.1</sparkle:shortVersionString></item></channel></rss>
"#;
        let signature =
            base64::engine::general_purpose::STANDARD.encode(key.sign(xml.as_bytes()).to_bytes());
        let feed = format!(
            "{}<!-- sparkle-signatures:\nedSignature: {}\nlength: {}\n-->\n",
            xml,
            signature,
            xml.len()
        );
        verify_feed(&feed, &key.verifying_key()).unwrap();
        let tampered = feed.replace("1.0.1", "9.9.9");
        assert!(verify_feed(&tampered, &key.verifying_key()).is_err());
    }

    #[test]
    fn parses_enclosure() {
        let xml = r#"<item><sparkle:shortVersionString>1.2.3</sparkle:shortVersionString><enclosure url="https://x/setup.exe" length="12" sparkle:edSignature="AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="/></item>"#;
        let item = parse_feed(xml).unwrap().unwrap();
        assert_eq!(item.version, "1.2.3");
        assert_eq!(item.length, 12);
    }

    #[test]
    fn reads_and_removes_install_failure_record() {
        let dir =
            std::env::temp_dir().join(format!("ldodns-update-failure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let setup = dir.join("LDoDNS-1.0.1-windows-x64-setup.exe");
        let record = dir.join(super::INSTALL_FAILURE_FILE);
        let sha = "ab".repeat(32);
        let payload = format!(
            r#"{{"error":"installer failed","version":"1.0.1","setup":{},"sha256":"{sha}"}}"#,
            serde_json::to_string(&setup).unwrap()
        );
        std::fs::write(&record, payload).unwrap();
        let failure = super::take_install_failure(&dir).expect("failure record should parse");
        assert_eq!(failure.error, "installer failed");
        assert_eq!(failure.downloaded.version, "1.0.1");
        assert_eq!(failure.downloaded.path, setup);
        assert_eq!(failure.downloaded.sha256, [0xab; 32]);
        assert!(!record.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_removes_current_and_older_packages() {
        let dir =
            std::env::temp_dir().join(format!("ldodns-update-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("LDoDNS-0.9.0-windows-x64-setup.exe");
        let current = dir.join("LDoDNS-1.0.0-windows-x64-setup.exe");
        let newer = dir.join("LDoDNS-1.1.0-windows-x64-setup.exe");
        let part = dir.join("LDoDNS-1.1.0-windows-x64-setup.exe.part");
        for path in [&old, &current, &newer, &part] {
            std::fs::write(path, b"x").unwrap();
        }
        super::cleanup_old_packages(&dir, "1.0.0");
        assert!(!old.exists());
        assert!(!current.exists());
        assert!(newer.exists());
        assert!(!part.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
