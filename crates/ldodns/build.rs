//! 生成 Windows 图标、版本信息与管理员权限清单。
#![allow(missing_docs)]
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LDODNS_DEV_NO_ADMIN");
    println!("cargo:rerun-if-changed=../../assets/icons/ldodns.ico");
    println!("cargo:rerun-if-changed=../../VERSION");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../VERSION"))
            .unwrap_or_else(|_| "1.0.0".to_string());
    let version = version.trim();
    let numeric = if version.matches('.').count() == 2 {
        format!("{version}.0")
    } else {
        version.to_string()
    };
    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="amd64" name="LDoDNS" type="win32"/>
  <description>LDoDNS</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icons/ldodns.ico");
    if std::env::var_os("LDODNS_DEV_NO_ADMIN").is_none() {
        res.set_manifest(manifest);
    }
    res.set("FileDescription", "LDoDNS — Linux.do 安全 DNS 加速器");
    res.set("ProductName", "LDoDNS");
    res.set("OriginalFilename", "ldodns.exe");
    res.set("FileVersion", &numeric);
    res.set("ProductVersion", version);
    if let Err(err) = res.compile() {
        panic!("compile Windows resources failed: {err}");
    }
}
