//! Windows 版 appcast 生成：`appcast-windows.xml`，签名块位于文件末尾。

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};

const FEED_FILE: &str = "appcast-windows.xml";
const PREFIX: &str = "LDoDNS-";
const SUFFIX: &str = "-windows-x64-setup.exe";

struct Package {
    version: String,
    name: String,
    length: u64,
    signature: String,
}

/// 生成并写出签名后的 `appcast-windows.xml`。
pub fn write(out: &Path, base: &str, files: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if files.is_empty() {
        return Err("没有给出更新包".into());
    }
    let key = signing_key()?;
    let mut packages = Vec::new();
    for file in files {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| format!("{} 没有文件名", file.display()))?;
        let version = name
            .strip_prefix(PREFIX)
            .and_then(|s| s.strip_suffix(SUFFIX))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{name} 不是 LDoDNS-<版本>-windows-x64-setup.exe"))?
            .to_owned();
        let bytes = fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let signature = STANDARD.encode(key.sign(&bytes).to_bytes());
        packages.push(Package {
            version,
            name,
            length: bytes.len() as u64,
            signature,
        });
    }
    packages.sort_by(|a, b| version_cmp(&b.version, &a.version));
    let items: String = packages
        .iter()
        .map(|p| {
            format!(
                "    <item>\n      <title>{v}</title>\n      <sparkle:version>{v}</sparkle:version>\n      \
                 <sparkle:shortVersionString>{v}</sparkle:shortVersionString>\n      \
                 <enclosure url=\"{url}\" length=\"{len}\" type=\"application/octet-stream\" \
                 sparkle:os=\"windows\" arch=\"x86_64\" installer=\"nsis\" sparkle:edSignature=\"{sig}\"/>\n    </item>\n",
                v = escape(&p.version),
                url = escape(&format!("{}/{}", base.trim_end_matches('/'), p.name)),
                len = p.length,
                sig = escape(&p.signature),
            )
        })
        .collect();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <rss version=\"2.0\" xmlns:sparkle=\"http://www.andymatuschak.org/xml-namespaces/sparkle\">\n  \
         <channel>\n    <title>LDoDNS</title>\n{items}  </channel>\n</rss>\n"
    );
    let bytes = xml.as_bytes();
    let signature = STANDARD.encode(key.sign(bytes).to_bytes());
    let feed = format!(
        "{xml}<!-- sparkle-signatures:\nedSignature: {signature}\nlength: {}\n-->\n",
        bytes.len()
    );
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let path = out.join(FEED_FILE);
    fs::write(&path, feed).map_err(|e| e.to_string())?;
    Ok(vec![path])
}

fn signing_key() -> Result<SigningKey, String> {
    let encoded = if let Ok(value) = std::env::var("LDODNS_UPDATE_PRIVATE_KEY") {
        value.trim().to_owned()
    } else if let Some(path) = std::env::var_os("LDODNS_SPARKLE_KEY_FILE") {
        fs::read_to_string(&path)
            .map_err(|e| format!("读取私钥文件失败：{e}"))?
            .trim()
            .to_owned()
    } else {
        return Err("缺少 LDODNS_UPDATE_PRIVATE_KEY（或 LDODNS_SPARKLE_KEY_FILE）".into());
    };
    let seed = STANDARD
        .decode(encoded.trim())
        .map_err(|_| "更新私钥不是有效的 base64".to_string())?;
    let seed: [u8; 32] = seed
        .try_into()
        .map_err(|_| "更新私钥必须是 32 字节 Ed25519 种子".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |v: &str| -> Vec<u64> {
        v.split(['.', '-', '+'])
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    parse(a).cmp(&parse(b))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
