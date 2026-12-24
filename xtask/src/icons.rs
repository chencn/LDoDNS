//! 图标产物命令：把仓库源图标复制到指定目录。

use std::fs;
use std::path::Path;

/// 把 `assets/icons/ldodns.ico` 与 PNG 复制到 `out`。
pub fn write(out: &Path) -> Result<(), String> {
    let icons = crate::root().join("assets/icons");
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    for name in ["ldodns.ico", "ldodns-64.png", "ldodns-256.png"] {
        let from = icons.join(name);
        if !from.is_file() {
            return Err(format!("缺少图标源文件 {}", from.display()));
        }
        fs::copy(&from, out.join(name)).map_err(|e| e.to_string())?;
    }
    Ok(())
}
