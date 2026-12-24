//! Windows-only platform integration for LDoDNS.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_FAILED,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, PostMessageW, SW_HIDE,
    SW_NORMAL, SW_RESTORE, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow, WM_CLOSE,
    WM_SETICON,
};

pub fn ensure_elevated(http_port: u16, https_port: u16, for_setup: bool) -> Result<()> {
    let needs_privilege = for_setup || http_port < 1024 || https_port < 1024;
    if needs_privilege && !is_elevated() {
        bail!("this command requires administrator privileges");
    }
    Ok(())
}

pub fn is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    unsafe { CloseHandle(token) };
    ok != 0 && elevation.TokenIsElevated != 0
}

pub fn run_elevated(executable: &Path, args: &[String]) -> Result<()> {
    let exe_wide = wide_null(executable.as_os_str());
    let verb_wide = wide_null("runas");
    let params = windows_command_line(args);
    let params_wide = wide_null(&params);

    let mut execute_info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: std::ptr::null_mut::<std::ffi::c_void>() as HWND,
        lpVerb: verb_wide.as_ptr(),
        lpFile: exe_wide.as_ptr(),
        lpParameters: params_wide.as_ptr(),
        lpDirectory: std::ptr::null(),
        nShow: SW_NORMAL,
        ..unsafe { std::mem::zeroed() }
    };

    let launched = unsafe { ShellExecuteExW(&mut execute_info) };
    if launched == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!(
                "failed to elevate {} with ShellExecuteExW",
                executable.display()
            )
        });
    }

    if execute_info.hProcess.is_null() {
        bail!("ShellExecuteExW did not return a process handle");
    }

    let process = HandleGuard(execute_info.hProcess);
    let wait_result = unsafe { WaitForSingleObject(process.0, INFINITE) };
    if wait_result == WAIT_FAILED {
        return Err(std::io::Error::last_os_error())
            .context("failed while waiting for elevated process");
    }

    let mut exit_code = 0u32;
    let exit_code_ok = unsafe { GetExitCodeProcess(process.0, &mut exit_code) };
    if exit_code_ok == 0 {
        return Err(std::io::Error::last_os_error())
            .context("failed to fetch elevated process exit code");
    }

    if exit_code != 0 {
        bail!("elevated command exited with code {exit_code}");
    }

    Ok(())
}

pub fn flush_dns_cache() -> Result<()> {
    run_command("ipconfig", &["/flushdns"])
}

pub fn prepare_windows_cli_stdio(args: &[OsString]) {
    if args.len() <= 1 {
        return;
    }

    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    if attached == 0 {
        return;
    }

    let input = open_windows_console_device("CONIN$", FILE_GENERIC_READ | FILE_GENERIC_WRITE);
    if input != INVALID_HANDLE_VALUE {
        unsafe {
            let _ = SetStdHandle(STD_INPUT_HANDLE, input);
        }
    }

    let output = open_windows_console_device("CONOUT$", FILE_GENERIC_READ | FILE_GENERIC_WRITE);
    if output != INVALID_HANDLE_VALUE {
        unsafe {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, output);
            let _ = SetStdHandle(STD_ERROR_HANDLE, output);
        }
    }
}

fn open_windows_console_device(name: &str, access: u32) -> HANDLE {
    let wide = wide_null(name);
    unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    }
}

pub fn spawn_detached(executable: &Path, args: &[String]) -> Result<u32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);

    let child = command
        .spawn()
        .with_context(|| format!("failed to spawn detached {}", executable.display()))?;
    let initial_pid = child.id();

    let executable_name = executable
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid executable name {}", executable.display()))?;
    if let Some(resolved_pid) = find_spawned_windows_child(initial_pid, executable_name)? {
        return Ok(resolved_pid);
    }

    Ok(initial_pid)
}

pub fn terminate_process(pid: u32) -> Result<()> {
    run_command("taskkill", &["/PID", &pid.to_string(), "/T", "/F"])
}

pub fn terminate_process_force(pid: u32) -> Result<()> {
    run_command("taskkill", &["/PID", &pid.to_string(), "/T", "/F"])
}

pub fn is_process_running(pid: u32) -> bool {
    is_windows_process_running(pid)
}

/// 判断 PID 是否仍是当前 `ldodns.exe` 可执行文件对应的存活进程。
/// 用于避免 PID 被系统复用给其他程序后，把陌生进程误判成守护进程/GUI，
/// 甚至在停止服务时误杀其他进程。
pub fn is_current_executable_process(pid: u32) -> bool {
    match std::env::current_exe() {
        Ok(expected) => is_process_running_exe(pid, &expected),
        Err(_) => is_process_running(pid),
    }
}

fn is_process_running_exe(pid: u32, expected_exe: &Path) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let handle = HandleGuard(handle);

    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    if ok == 0 || exit_code != STILL_ACTIVE as u32 {
        return false;
    }

    let mut buffer = vec![0u16; 1024];
    let mut length = buffer.len() as u32;
    let queried =
        unsafe { QueryFullProcessImageNameW(handle.0, 0, buffer.as_mut_ptr(), &mut length) };
    if queried == 0 || length == 0 {
        return false;
    }
    let actual = String::from_utf16_lossy(&buffer[..length as usize]);
    normalize_exe_path(&actual) == normalize_exe_path(&expected_exe.to_string_lossy())
}

fn normalize_exe_path(path: &str) -> String {
    path.trim_start_matches(r"\\?\").to_ascii_lowercase()
}

pub fn ensure_loopback_alias() -> Result<()> {
    Ok(())
}

pub fn remove_loopback_alias() -> Result<()> {
    Ok(())
}

fn is_windows_process_running(pid: u32) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let handle = HandleGuard(handle);

    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

pub fn install_ca(ca_cert_path: &Path, common_name: &str) -> Result<()> {
    let _ = uninstall_ca(common_name);
    let path = ca_cert_path.to_string_lossy();
    run_command(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            &format!(
                "Import-Certificate -FilePath '{}' -CertStoreLocation Cert:\\LocalMachine\\Root",
                path
            ),
        ],
    )?;
    println!("installed root certificate: {common_name}");
    Ok(())
}

pub fn uninstall_ca(common_name: &str) -> Result<()> {
    let _ = run_command(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            &format!(
                "Get-ChildItem Cert:\\LocalMachine\\Root\\* | Where-Object {{ $_.Subject -like '*{}*' }} | Remove-Item -Force",
                common_name
            ),
        ],
    );
    Ok(())
}

pub fn sync_user_ownership(_path: &Path) -> Result<()> {
    Ok(())
}

pub fn update_windows_shortcuts_for_exe(executable: &Path) -> Result<()> {
    let script = format!(
        r#"
$exe = '{exe}'
$roots = @(
  [Environment]::GetFolderPath('Desktop'),
  [Environment]::GetFolderPath('CommonDesktopDirectory'),
  [Environment]::GetFolderPath('Programs'),
  [Environment]::GetFolderPath('CommonPrograms')
) | Where-Object {{ $_ -and (Test-Path $_) }} | Select-Object -Unique
$shell = New-Object -ComObject WScript.Shell
foreach ($root in $roots) {{
  Get-ChildItem -Path $root -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue | ForEach-Object {{
    try {{
      $shortcut = $shell.CreateShortcut($_.FullName)
      if ($shortcut.TargetPath -and $shortcut.TargetPath.ToLowerInvariant() -eq $exe.ToLowerInvariant()) {{
        $shortcut.IconLocation = "$exe,0"
        $shortcut.Save()
      }}
    }} catch {{}}
  }}
}}
if (Get-Command ie4uinit.exe -ErrorAction SilentlyContinue) {{
  Start-Process ie4uinit.exe -ArgumentList '-show' -WindowStyle Hidden -Wait -ErrorAction SilentlyContinue
}}
"#,
        exe = powershell_literal(executable),
    );

    run_powershell_file(&script)
}

pub fn hide_app_window(hwnd: isize) -> Result<()> {
    let hwnd = hwnd as HWND;
    let shown = unsafe { ShowWindow(hwnd, SW_HIDE) };
    let _ = shown;
    Ok(())
}

pub fn restore_app_window(hwnd: isize) -> Result<()> {
    let hwnd = hwnd as HWND;
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        ShowWindow(hwnd, SW_RESTORE);
        SetForegroundWindow(hwnd);
    }
    Ok(())
}

pub fn close_app_window(hwnd: isize) -> Result<()> {
    let hwnd = hwnd as HWND;
    let posted = unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    if posted == 0 {
        return Err(std::io::Error::last_os_error()).context("failed to post close message");
    }
    Ok(())
}

pub fn apply_app_window_icon(hwnd: isize) -> Result<()> {
    let hwnd = hwnd as HWND;
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if instance.is_null() {
        return Err(std::io::Error::last_os_error()).context("failed to get module handle");
    }

    let flags = LR_DEFAULTSIZE | LR_SHARED;
    let resource = std::ptr::without_provenance::<u16>(1);
    let small_icon = unsafe { LoadImageW(instance, resource, IMAGE_ICON, 32, 32, flags) };
    let big_icon = unsafe { LoadImageW(instance, resource, IMAGE_ICON, 256, 256, flags) };

    if small_icon.is_null() || big_icon.is_null() {
        return Err(std::io::Error::last_os_error()).context("failed to load icon resource");
    }

    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small_icon as isize);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, big_icon as isize);
    }

    Ok(())
}

pub fn run_command(command: &str, args: &[&str]) -> Result<()> {
    let mut child = Command::new(command);
    child.args(args);
    configure_hidden_windows_command(&mut child);
    let output = child
        .output()
        .with_context(|| format!("failed to execute {command}"))?;

    if !output.status.success() {
        bail!(
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    Ok(())
}

/// Git for Windows 默认使用 OpenSSL 自带 CA 包，不读 Windows 根证书存储。
/// 对 LDoDNS 接管的域名改用 schannel 后端，使 Git 能信任已安装到系统存储的 LDoDNS 根证书。
pub fn configure_git_schannel_hosts(hosts: &[String]) -> Result<usize> {
    let hosts: Vec<&str> = hosts
        .iter()
        .map(|host| host.trim())
        .filter(|host| {
            !host.is_empty()
                && !host.contains('*')
                && !host.contains('/')
                && !host.contains(':')
                && !host.contains(' ')
        })
        .collect();
    if hosts.is_empty() {
        return Ok(0);
    }

    let git = find_git_executable().context("未找到 Git 可执行文件")?;
    let mut configured = 0;
    for host in hosts {
        let key = format!("http.https://{host}.sslBackend");
        let mut child = Command::new(&git);
        child.args(["config", "--global", "--replace-all", &key, "schannel"]);
        configure_hidden_windows_command(&mut child);
        let output = child
            .output()
            .with_context(|| format!("failed to execute {}", git.display()))?;
        if !output.status.success() {
            bail!(
                "git config failed for {key}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        configured += 1;
    }
    Ok(configured)
}

fn find_git_executable() -> Option<PathBuf> {
    let mut check = Command::new("git");
    check.arg("--version");
    configure_hidden_windows_command(&mut check);
    if let Ok(output) = check.output()
        && output.status.success()
    {
        return Some(PathBuf::from("git"));
    }

    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Git\cmd\git.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Git\cmd\git.exe"),
    ];
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join(r"Programs\Git\cmd\git.exe"));
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn configure_hidden_windows_command(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

fn run_powershell_file(script: &str) -> Result<()> {
    let script_path = std::env::temp_dir().join(format!(
        "ldodns-shortcut-refresh-{}.ps1",
        std::process::id()
    ));
    fs::write(&script_path, script)
        .with_context(|| format!("failed to write {}", script_path.display()))?;

    let result = (|| -> Result<()> {
        let mut command = Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]);
        command.arg(&script_path);
        configure_hidden_windows_command(&mut command);
        let output = command.output().context("failed to run powershell")?;
        if !output.status.success() {
            bail!(
                "powershell failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    })();

    let _ = fs::remove_file(&script_path);
    result
}

fn powershell_literal(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

fn find_spawned_windows_child(parent_pid: u32, executable_name: &str) -> Result<Option<u32>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);

    while std::time::Instant::now() < deadline {
        if let Some(pid) = snapshot_windows_child_pid(parent_pid, executable_name)? {
            return Ok(Some(pid));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    Ok(None)
}

fn snapshot_windows_child_pid(parent_pid: u32, executable_name: &str) -> Result<Option<u32>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error())
            .context("failed to snapshot Windows process list");
    }
    let snapshot = HandleGuard(snapshot);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };

    let mut ok = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while ok != 0 {
        if entry.th32ParentProcessID == parent_pid
            && windows_process_name(&entry).eq_ignore_ascii_case(executable_name)
        {
            return Ok(Some(entry.th32ProcessID));
        }
        ok = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }

    let last_error = unsafe { GetLastError() };
    if last_error != 0 && last_error != 18 {
        return Err(std::io::Error::from_raw_os_error(last_error as i32))
            .context("failed to iterate Windows process list");
    }

    Ok(None)
}

fn windows_process_name(entry: &PROCESSENTRY32W) -> String {
    let len = entry
        .szExeFile
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(entry.szExeFile.len());
    String::from_utf16_lossy(&entry.szExeFile[..len])
}

fn wide_null(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.as_ref().encode_wide().chain(Some(0)).collect()
}

fn windows_command_line(args: &[String]) -> String {
    args.iter()
        .map(|arg| windows_quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn windows_quote_arg(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".to_string();
    }

    let needs_quotes = value.chars().any(|ch| matches!(ch, ' ' | '\t' | '"'));
    if !needs_quotes {
        return value.to_string();
    }

    let mut result = String::from("\"");
    let mut backslashes = 0;
    for ch in value.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                result.push_str(&"\\".repeat(backslashes * 2 + 1));
                result.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    result.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                }
                result.push(ch);
            }
        }
    }
    if backslashes > 0 {
        result.push_str(&"\\".repeat(backslashes * 2));
    }
    result.push('"');
    result
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Show a native error message box.
pub fn show_error_message(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: pointers are valid NUL-terminated UTF-16 strings for the duration of the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Cross-process machine lock backed by `LockFileEx`; released automatically when the process exits.
pub struct InstanceLock {
    _file: fs::File,
}

/// Try to acquire the machine-wide GUI instance lock without blocking.
pub fn try_acquire_instance_lock(path: &Path) -> Result<Option<InstanceLock>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    // SAFETY: OVERLAPPED is a plain Win32 struct that is valid when zeroed.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: file handle stays alive for the duration of the call and the lock is tied to it.
    let locked = unsafe {
        LockFileEx(
            file.as_raw_handle() as HANDLE,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if locked != 0 {
        return Ok(Some(InstanceLock { _file: file }));
    }
    // SAFETY: no pointers are involved; reads the calling thread's last error.
    let error = unsafe { GetLastError() };
    if error == ERROR_LOCK_VIOLATION {
        Ok(None)
    } else {
        bail!("failed to lock {}: windows error {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::{is_current_executable_process, is_process_running_exe};
    use std::path::Path;

    #[test]
    fn matches_process_only_for_expected_executable() {
        let exe = std::env::current_exe().unwrap();
        let pid = std::process::id();
        assert!(is_process_running_exe(pid, &exe));
        assert!(is_current_executable_process(pid));
        assert!(!is_process_running_exe(
            pid,
            Path::new(r"C:\Windows\System32\notepad.exe")
        ));
    }

    #[test]
    fn rejects_missing_process() {
        assert!(!is_current_executable_process(u32::MAX));
    }
}
