#![allow(missing_docs)]
//! LDoDNS 开发自动化：`icons` 与 `windows-appcast`。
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

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod feed;
mod icons;

/// 返回 workspace 根目录。
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask 在 workspace 根目录下")
        .to_path_buf()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("icons") if args.len() == 2 => icons::write(Path::new(&args[1])).map(|_| true),
        Some("windows-appcast") => appcast(&args),
        _ => {
            eprintln!(
                "用法：cargo xtask icons <目录> | windows-appcast <目录> <下载地址> <安装包>…"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("xtask：{err}");
            ExitCode::FAILURE
        }
    }
}

fn appcast(args: &[String]) -> Result<bool, String> {
    let (Some(out), Some(base), true) = (args.get(1), args.get(2), args.len() > 3) else {
        return Err("用法：cargo xtask windows-appcast <目录> <下载地址> <安装包>…".into());
    };
    let files: Vec<PathBuf> = args[3..].iter().map(PathBuf::from).collect();
    feed::write(Path::new(out), base, &files).map(|written| {
        for path in written {
            println!("{}", path.display());
        }
        true
    })
}
