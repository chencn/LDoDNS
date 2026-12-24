use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

use crate::paths::AppPaths;
use ldodns_platform::sync_user_ownership;

/// Rotate operations.log before it grows unbounded (a few months of proxy
/// traffic was observed reaching >100MB, which the UI then re-read on every
/// refresh). Keep one previous generation next to the active file.
const MAX_LOG_SIZE: u64 = 8 * 1024 * 1024;

pub fn append(paths: &AppPaths, level: &str, action: &str, message: &str) -> Result<()> {
    if let Some(parent) = paths.runtime_log_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    if let Ok(metadata) = fs::metadata(&paths.runtime_log_path) {
        if metadata.len() >= MAX_LOG_SIZE {
            let rotated = paths.runtime_log_path.with_extension("log.1");
            let _ = fs::rename(&paths.runtime_log_path, rotated);
        }
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.runtime_log_path)
        .with_context(|| format!("failed to open {}", paths.runtime_log_path.display()))?;

    writeln!(
        file,
        "[{}] {:<5} {:<14} {}",
        format_local_timestamp(unix_timestamp_secs()?),
        level,
        action,
        sanitize_message(message)
    )
    .with_context(|| format!("failed to write {}", paths.runtime_log_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to sync {}", paths.runtime_log_path.display()))?;
    sync_user_ownership(&paths.runtime_log_path)?;
    Ok(())
}

pub fn read_recent_lines(paths: &AppPaths, max_lines: usize) -> Result<Vec<String>> {
    if max_lines == 0 || !paths.runtime_log_path.exists() {
        return Ok(Vec::new());
    }

    // operations.log grows without bound while the proxy runs; reading the
    // whole file (observed at >100MB) on every UI refresh burns noticeable
    // CPU. Seek to the tail and parse only a fixed window instead.
    const TAIL_WINDOW: u64 = 64 * 1024;

    let mut file = fs::File::open(&paths.runtime_log_path)
        .with_context(|| format!("failed to open {}", paths.runtime_log_path.display()))?;
    let size = file.metadata()?.len();
    let window = size.min(TAIL_WINDOW);
    let start = size - window;

    file.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; window as usize];
    file.read_exact(&mut buf).with_context(|| {
        format!(
            "failed to read tail of {}",
            paths.runtime_log_path.display()
        )
    })?;

    let text = String::from_utf8_lossy(&buf);
    // When the window starts mid-file the first line is likely a partial
    // entry left over at the seek boundary, so skip it.
    let skip_first = usize::from(start > 0);
    let mut lines = text
        .lines()
        .skip(skip_first)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(format_log_line)
        .collect::<Vec<_>>();

    if lines.len() > max_lines {
        lines.drain(0..lines.len() - max_lines);
    }
    Ok(lines)
}

/// 兼容旧日志中的 `[unix秒]` 前缀，读取时统一显示为本地时间。
fn format_log_line(line: &str) -> String {
    let Some(rest) = line.strip_prefix('[') else {
        return line.to_owned();
    };
    let Some((timestamp, suffix)) = rest.split_once(']') else {
        return line.to_owned();
    };
    if timestamp.is_empty() || !timestamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return line.to_owned();
    }
    let Ok(unix_secs) = timestamp.parse::<u64>() else {
        return line.to_owned();
    };
    format!("[{}]{}", format_local_timestamp(unix_secs), suffix)
}

#[cfg(windows)]
fn format_local_timestamp(unix_secs: u64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

    const UNIX_EPOCH_FILETIME_SECS: u64 = 11_644_473_600;
    let Some(ticks) = unix_secs
        .checked_add(UNIX_EPOCH_FILETIME_SECS)
        .and_then(|secs| secs.checked_mul(10_000_000))
    else {
        return unix_secs.to_string();
    };
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: 两个结构体均为本函数内有效的栈变量，API 仅写入其内容。
    let converted = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    if !converted {
        return unix_secs.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
    )
}

#[cfg(not(windows))]
fn format_local_timestamp(unix_secs: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(unix_secs as i64)
        .map(|value| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                value.year(),
                u8::from(value.month()),
                value.day(),
                value.hour(),
                value.minute(),
                value.second()
            )
        })
        .unwrap_or_else(|_| unix_secs.to_string())
}

fn sanitize_message(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

fn unix_timestamp_secs() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| anyhow!("system time is before unix epoch: {error}"))?
        .as_secs())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{append, read_recent_lines};
    use crate::paths::AppPaths;

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn read_recent_lines_only_returns_tail() {
        let root = create_test_dir("read_recent_lines_only_returns_tail");
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.runtime_dir).unwrap();

        append(&paths, "INFO", "start", "one").unwrap();
        append(&paths, "INFO", "start", "two").unwrap();
        append(&paths, "INFO", "start", "three").unwrap();

        let lines = read_recent_lines(&paths, 2).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("two"));
        assert!(lines[1].contains("three"));

        cleanup_test_dir(&root);
    }

    fn create_test_dir(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        path.push(format!("ldodns-runtime-log-{name}-{id}"));
        if path.exists() {
            let _ = std::fs::remove_dir_all(&path);
        }
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn cleanup_test_dir(path: &PathBuf) {
        if path.exists() {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    fn test_paths(root: &PathBuf) -> AppPaths {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let runtime_dir = data_dir.join("runtime");
        let cert_dir = data_dir.join("certs");
        let update_dir = data_dir.join("update");

        AppPaths {
            config_path: config_dir.join("ldodns.toml"),
            config_dir,
            data_dir,
            runtime_dir: runtime_dir.clone(),
            cert_dir,
            update_dir,
            state_path: runtime_dir.join("service-state.json"),
            pid_path: runtime_dir.join("ldodns.pid"),
            ui_lease_path: runtime_dir.join("ui-lease.json"),
            ui_window_path: runtime_dir.join("ui-window.json"),
            runtime_log_path: runtime_dir.join("operations.log"),
            hosts_backup_path: runtime_dir.join("hosts.backup"),
            hosts_backup_meta_path: runtime_dir.join("hosts.backup.json"),
        }
    }
}
