//! Windows logon task management for LDoDNS.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    if !is_elevated() {
        return rerun_windows_autostart_command(exe, Some(config_path), "enable-autostart");
    }

    let exe = absolute_display_path(exe);
    let config = absolute_display_path(config_path);
    let xml = windows_task_xml(&exe, &config)?;
    create_windows_scheduled_task(&xml)?;
    remove_windows_run_entry()?;
    Ok(())
}

fn platform_disable() -> Result<()> {
    let scheduled_task_exists = windows_scheduled_task_exists()?;
    if scheduled_task_exists && !is_elevated() {
        let exe = std::env::current_exe().context("failed to locate current executable")?;
        return rerun_windows_autostart_command(&exe, None, "disable-autostart");
    }

    if scheduled_task_exists {
        delete_windows_scheduled_task()?;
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
    let mut command = Command::new("schtasks");
    command.args(["/query", "/tn", AUTOSTART_TASK_NAME]);
    hide_windows_window(&mut command);
    let output = command.output().context("failed to invoke schtasks.exe")?;
    Ok(output.status.success())
}

fn create_windows_scheduled_task(xml: &str) -> Result<()> {
    let path = write_task_xml_file(xml)?;
    let result = (|| -> Result<()> {
        let mut command = Command::new("schtasks");
        command
            .args(["/create", "/tn", AUTOSTART_TASK_NAME, "/xml"])
            .arg(&path)
            .arg("/f");
        hide_windows_window(&mut command);
        let output = command.output().context("failed to invoke schtasks.exe")?;
        if !output.status.success() {
            bail!(
                "schtasks /create failed: {}",
                windows_command_message(&output)
            );
        }
        Ok(())
    })();
    let _ = fs::remove_file(&path);
    result
}

fn delete_windows_scheduled_task() -> Result<()> {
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
    Ok(())
}

fn write_task_xml_file(xml: &str) -> Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("ldodns-autostart-{}.xml", std::process::id()));
    let mut bytes = Vec::with_capacity(xml.len() * 2 + 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&path, bytes).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

fn windows_task_xml(exe: &str, config: &str) -> Result<String> {
    let sid = current_user_sid()?;
    let sid = xml_escape(&sid);
    let exe = xml_escape(exe);
    let args = xml_escape(&format!("--config \"{config}\" {AUTOSTART_FLAG} gui"));
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>LDoDNS autostart</Description>
    <URI>\{task}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>"#,
        task = AUTOSTART_TASK_NAME,
    ))
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn current_user_sid() -> Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        bail!(
            "OpenProcessToken failed: {}",
            std::io::Error::last_os_error()
        );
    }

    let result = (|| -> Result<String> {
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            bail!(
                "GetTokenInformation size failed: {}",
                std::io::Error::last_os_error()
            );
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buffer = vec![0usize; words];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            bail!(
                "GetTokenInformation failed: {}",
                std::io::Error::last_os_error()
            );
        }
        let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let mut sid_string: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_string) } == 0 {
            bail!(
                "ConvertSidToStringSidW failed: {}",
                std::io::Error::last_os_error()
            );
        }
        let sid = unsafe { pwstr_to_string(sid_string) };
        unsafe { LocalFree(sid_string.cast()) };
        Ok(sid)
    })();

    unsafe { CloseHandle(token) };
    result
}

unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}

fn remove_windows_run_entry() -> Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW,
    };

    let subkey = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = wide_null(AUTOSTART_DISPLAY_NAME);
    let mut key: HKEY = std::ptr::null_mut();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return Ok(());
    }

    let mut value_type = 0u32;
    let mut size = 0u32;
    let query = unsafe {
        RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if query == ERROR_FILE_NOT_FOUND {
        unsafe { RegCloseKey(key) };
        return Ok(());
    }
    if query != ERROR_SUCCESS {
        unsafe { RegCloseKey(key) };
        return Ok(());
    }

    let deleted = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
    unsafe { RegCloseKey(key) };
    if deleted != ERROR_SUCCESS && deleted != ERROR_FILE_NOT_FOUND {
        bail!("reg delete failed (code {deleted})");
    }
    Ok(())
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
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
