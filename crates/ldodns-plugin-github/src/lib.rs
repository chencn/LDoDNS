//! LDoDNS 的 GitHub 下载加速插件实现。
//!
//! 只加速通过 gh-proxy 可用的文件下载与 git clone 资源，不代理 GitHub 网页，
//! 不实现 git push。实际启用由宿主根据配置决定；本 DLL 只在启用后被加载并导出配置。

#![allow(missing_docs)]
#![allow(unsafe_code)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::missing_safety_doc
)]

use std::ffi::CString;
use std::sync::OnceLock;

const ABI_VERSION: u32 = 1;

const PROFILE_JSON: &str = r#"{
  "proxy_domains": [
    "github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "gist.githubusercontent.com"
  ],
  "hosts_domains": [
    "github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "gist.githubusercontent.com"
  ],
  "certificate_domains": [
    "github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "gist.githubusercontent.com"
  ],
  "optional_ech_domains": [
    "github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "gist.githubusercontent.com"
  ],
  "relay": {
    "prefix": "https://gh-proxy.com/",
    "hosts": [
      "raw.githubusercontent.com",
      "codeload.github.com",
      "gist.githubusercontent.com"
    ],
    "path_hosts": [
      "github.com"
    ],
    "path_contains": [
      "/releases/download/",
      "/releases/latest/download/",
      "/archive/",
      "/raw/",
      "/zipball/",
      "/tarball/",
      "/info/refs",
      "/git-upload-pack"
    ]
  }
}"#;

/// 返回插件宿主与 DLL 之间的 ABI 版本。
#[unsafe(no_mangle)]
pub extern "C" fn ldodns_plugin_abi_version() -> u32 {
    ABI_VERSION
}

/// 返回静态的加速配置 JSON，指针在进程生命周期内保持有效。
#[unsafe(no_mangle)]
pub extern "C" fn ldodns_plugin_profile_json() -> *const std::ffi::c_char {
    static PROFILE: OnceLock<CString> = OnceLock::new();
    PROFILE
        .get_or_init(|| CString::new(PROFILE_JSON).expect("plugin profile must not contain NUL"))
        .as_ptr()
}
