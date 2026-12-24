//! Windows logon task management for LDoDNS.

use std::path::Path;

use crate::platform::{is_elevated, run_elevated};
use anyhow::{Context, Result, bail};

const AUTOSTART_DISPLAY_NAME: &str = "LDoDNS";
const AUTOSTART_TASK_NAME: &str = AUTOSTART_DISPLAY_NAME;
const AUTOSTART_FLAG: &str = "--autostart";

pub fn enable(config_path: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("failed to locate current executable")?;
    enable_for_exe(&exe, config_path)
}

pub fn disable() -> Result<()> {
    platform_disable()
}

pub fn is_enabled() -> bool {
    platform_is_enabled().unwrap_or(false)
}

fn enable_for_exe(exe: &Path, config_path: &Path) -> Result<()> {
    platform_enable(exe, config_path)
}

fn platform_enable(exe: &Path, config_path: &Path) -> Result<()> {
    use std::process::Command;

    if !is_elevated() {
        return rerun_windows_autostart_command(exe, Some(config_path), "enable-autostart");
    }

    let exe = absolute_display_path(exe);
    let config = absolute_display_path(config_path);
    let value = windows_task_action(&exe, &config);

    let mut command = Command::new("schtasks");
    command.args([
        "/create",
        "/tn",
        AUTOSTART_TASK_NAME,
        "/sc",
        "onlogon",
        "/rl",
        "HIGHEST",
        "/tr",
        &value,
        "/f",
    ]);
    hide_windows_window(&mut command);
    let output = command.output().context("failed to invoke schtasks.exe")?;
    if !output.status.success() {
        bail!(
            "schtasks /create failed: {}",
            windows_command_message(&output)
        );
    }
    configure_windows_task_settings()?;
    remove_windows_run_entry()?;
    Ok(())
}

fn platform_disable() -> Result<()> {
    use std::process::Command;

    let scheduled_task_exists = windows_scheduled_task_exists()?;
    if scheduled_task_exists && !is_elevated() {
        let exe = std::env::current_exe().context("failed to locate current executable")?;
        return rerun_windows_autostart_command(&exe, None, "disable-autostart");
    }

    if scheduled_task_exists {
        let mut command = Command::new("schtasks");
        command.args(["/delete", "/tn", AUTOSTART_TASK_NAME, "/f"]);
        hide_windows_window(&mut command);
        let output = command.output().context("failed to invoke schtasks.exe")?;
        if !output.status.success() {
            bail!(
                "schtasks /delete failed: {}",
                windows_command_message(&output)
            );
        }
    }

    remove_windows_run_entry()?;
    Ok(())
}

fn platform_is_enabled() -> Result<bool> {
    windows_scheduled_task_exists()
}

fn rerun_windows_autostart_command(
    executable: &Path,
    config_path: Option<&Path>,
    subcommand: &str,
) -> Result<()> {
    let mut args = Vec::with_capacity(3);
    if let Some(config_path) = config_path {
        args.push("--config".to_string());
        args.push(absolute_display_path(config_path));
    }
    args.push(subcommand.to_string());
    run_elevated(executable, &args)
        .with_context(|| format!("failed to rerun {subcommand} with administrator privileges"))
}

fn windows_scheduled_task_exists() -> Result<bool> {
    use std::process::Command;

    let mut command = Command::new("schtasks");
    command.args(["/query", "/tn", AUTOSTART_TASK_NAME]);
    hide_windows_window(&mut command);
    let output = command.output().context("failed to invoke schtasks.exe")?;
    Ok(output.status.success())
}

fn remove_windows_run_entry() -> Result<()> {
    use std::process::Command;

    let run_key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    // 先用退出码确认同名 Run 项是否存在，避免依赖本地化错误文本判断“未找到”。
    let mut query = Command::new("reg");
    query.args(["query", run_key, "/v", AUTOSTART_DISPLAY_NAME]);
    hide_windows_window(&mut query);
    let query_output = query.output().context("failed to invoke reg.exe")?;
    if !query_output.status.success() {
        return Ok(());
    }

    let mut command = Command::new("reg");
    command.args(["delete", run_key, "/v", AUTOSTART_DISPLAY_NAME, "/f"]);
    hide_windows_window(&mut command);
    let output = command.output().context("failed to invoke reg.exe")?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map_or_else(|| "unknown".to_string(), |code| code.to_string());
        bail!("reg delete failed (exit code {code})");
    }
    Ok(())
}

fn configure_windows_task_settings() -> Result<()> {
    use std::process::Command;

    let task_name = powershell_single_quoted(AUTOSTART_TASK_NAME);
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $settings = New-ScheduledTaskSettingsSet \
           -AllowStartIfOnBatteries \
           -DontStopIfGoingOnBatteries \
           -StartWhenAvailable \
           -ExecutionTimeLimit (New-TimeSpan -Hours 72); \
         Set-ScheduledTask -TaskName {task_name} -Settings $settings | Out-Null"
    );

    let mut command = Command::new("powershell");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]);
    hide_windows_window(&mut command);
    let output = command
        .output()
        .context("failed to invoke powershell.exe")?;
    if !output.status.success() {
        bail!(
            "Set-ScheduledTask settings failed: {}",
            windows_command_message(&output)
        );
    }
    Ok(())
}

fn powershell_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn windows_task_action(exe: &str, config: &str) -> String {
    format!("\"{exe}\" --config \"{config}\" {AUTOSTART_FLAG} gui")
}

fn windows_command_message(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn hide_windows_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

fn absolute_display_path(path: &Path) -> String {
    let resolved = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let display = resolved.to_string_lossy().into_owned();
    strip_extended_length_prefix(display)
}

fn strip_extended_length_prefix(value: String) -> String {
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = value.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    value
}
