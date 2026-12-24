# LDoDNS 实现方案

> 状态：修订 15（管理员按机器安装；数据统一 `%ProgramData%\LDoDNS` 多用户共享；响应式可拖大界面；应用内升级含失败手动安装引导；卸载清数据；浅色默认可切换；统一代码风格、文件夹方式与升级流程）· 定稿
> 目标仓库：`chencn/LDoDNS`
> GUI 框架：cpui 0.4.3 + cpui-desktop 0.4.3

## 1. 目标与约束

| 项 | 结论 |
| --- | --- |
| 产品名 | 显示名 **LDoDNS**，中文名 Linux.do 安全 DNS 加速器，仓库名与命令名 `ldodns`，标识 `io.linuxdo.ldodns` |
| 平台 | **仅 Windows x64**，最低 **Windows 10 1809** |
| 分发与权限 | **只发管理员权限的每机器安装包**：NSIS EXE（`RequestExecutionLevel admin`，装到 `%ProgramFiles%\LDoDNS`）；`ldodns.exe` 清单嵌入 `requireAdministrator`。安装时 UAC 一次，之后开始/停止加速、证书、hosts、升级**全程无中途 UAC**；手动双击启动 GUI 时 Windows 弹一次 UAC（登录自启走计划任务，不弹） |
| 数据目录与多用户 | **全机共享**：配置、证书、运行时状态、备份、更新包统一放在 `%ProgramData%\LDoDNS`，同一台电脑多个 Windows 用户共用一份数据与同一个 daemon；安装器创建目录并收窄 ACL（`Administrators`/`SYSTEM` 完全控制，`update` 子目录对 `Users` 只读），防止证书私钥被普通用户读取 |
| 功能 | 完整覆盖 Windows 端：GUI、托盘、自启、全部 CLI 子命令、证书与 hosts 管理、DoH/ECH 代理 |
| 工程基线 | 按职责拆分 workspace crates，统一代码结构、应用内升级与发版流程 |
| 版本与更新通道 | 版本从 **1.0.0** 起；应用内更新读 `github.com/chencn/LDoDNS` 的 GitHub Releases（只做 stable 通道） |
| 主题 | 默认**浅色**，可在界面切换浅色/深色（持久化到 `ldodns.toml` 的 `theme`） |
| 界面 | cpui 重新设计、**响应式布局**，所有页面都允许用户拖大；标题栏只保留 − 和 × |
| 协议 | 不设开源协议，`publish = false`，不带 LICENSE |
| 不做 | macOS、Linux、Android 的所有代码与发布；便携版、MSI、Windows arm64/x86、egui/eframe 及 `vendor/egui-winit`、内嵌 CJK 字体 |

## 2. 总体架构

进程模型：安装器按管理员安装，可执行文件清单声明 `requireAdministrator`，因此 **GUI 进程本身就是管理员进程**；它启动的 `helper-start` / `helper-stop` 与 `daemon` 全部继承管理员令牌，不再需要在运行中调用 `ShellExecuteExW "runas"`。`ensure_elevated` / `run_elevated` 仅作为代码兜底保留（正常不会触发）。GUI 宿主使用 cpui，托盘与同用户单实例用 **cpui-desktop 0.4.3**（`Tray`、`SingleInstance`）；跨 Windows 用户的互斥用 `%ProgramData%\LDoDNS\runtime\instance.lock` 上的文件独占锁（`LockFileEx`）实现，保证全机只运行一个 GUI/daemon 体系。

```
ldodns.exe（GUI 进程，管理员权限：manifest requireAdministrator；cpui::run_in_background）
 ├─ main()          先 clap 解析；CLI 子命令直接执行；仅 GUI 分支先做 SingleInstance::acquire("io.linuxdo.ldodns")，Held 后再取全机 GUI 锁
 ├─ 主线程          App::ui / App::update：cpui_desktop::Tray 在此创建，托盘事件轮询
 ├─ UI 租约线程      独立线程；仅 GUI 持有租约（点开始加速或接管已有租约）时持续 touch ui-lease.json
 ├─ 动作线程        helper_start / helper_stop（已是管理员，无 UAC），等待完成
 └─ 状态轮询        service-state.json、operations.log 的 mtime
        │ spawn detached（继承管理员）
        ▼
ldodns daemon                       （管理员守护进程，独立于 GUI 存活；watchdog 依据 ui-lease.json 停服）
        └─ ldodns-proxy：本机 80/443 → DoH 取 HTTPS RR/ECH → 上游
```

文件契约（默认统一在 `%ProgramData%\LDoDNS\`）：`ldodns.toml`、`.version`、`certs/`、`runtime/service-state.json`、`runtime/ldodns.pid`、`runtime/ui-lease.json`（GUI 心跳租约，daemon watchdog 每 2 秒轮询，租约缺失/过期 8 秒即停服并恢复 hosts；作为崩溃/强杀兜底，升级不再依赖它等待）、`runtime/ui-window.json`、`runtime/operations.log`、`runtime/hosts.backup(.json)`、`runtime/instance.lock`、`update/`（下载并校验后的安装包，升级失败时留给用户手动安装）。`--config` 显式覆盖配置路径时，数据目录按同级规则确定（配置在 `config` 目录则用同级 `data`，否则与配置同目录）。

## 3. 代码结构

### 3.1 仓库布局

```
LDoDNS/
├─ Cargo.toml                 # workspace：resolver=3，members=["crates/*","xtask"]，default-members=["crates/ldodns"]
├─ Cargo.lock
├─ VERSION                    # 唯一版本源（首发 1.0.0）；各 crate 不带 version
├─ rust-toolchain.toml        # channel=1.99.1，profile=minimal，rustfmt+clippy
├─ rustfmt.toml               # edition="2024"
├─ clippy.toml                # doc-valid-idents、disallowed-methods（禁用 std 路径规范化）
├─ .cargo/config.toml         # xtask 别名；Windows msvc +crt-static
├─ .gitattributes / .gitignore
├─ .github/
│  ├─ actions/build-setup/action.yml   # 校验 source SHA + 按 rust-toolchain.toml 安装工具链
│  └─ workflows/              # ci.yml、release-tag.yml、release.yml、release-prepare.yml、release-windows.yml
├─ crates/                    # crate 分层；每个 crate 有 src/，模块用 foo.rs + foo/ 并列
│  ├─ ldodns/                 # 可执行入口 src/main.rs + build.rs（图标/版本资源/requireAdministrator 清单）
│  ├─ ldodns-app/             # cpui 应用：src/{app,pages,tray,theme,instance,actions,update_ui}.rs 等
│  ├─ ldodns-service/         # 服务编排：setup/start/stop/status/cleanup、daemon、UI lease、helper-start/stop
│  ├─ ldodns-proxy/           # 代理引擎：DoH、HTTPS RR/ECH、TLS 终止、上游转发
│  ├─ ldodns-core/            # config、paths、state、runtime_log、hosts、hosts_store、certs
│  ├─ ldodns-platform/        # Windows 系统适配：提权、进程、证书、DNS 刷新、全机锁、自启、快捷方式、CLI stdio
│  ├─ ldodns-update/          # 更新：src/lib.rs（appcast/验签/下载）+ src/installer.rs + src/installer/update.ps1
│  └─ ldodns-version/         # src/lib.rs：pub const VERSION = include_str!("../../../VERSION")
├─ xtask/                     # src/main.rs、icons.rs、feed.rs（提供 icons、windows-appcast）
├─ assets/
│  ├─ icons/                  # 图标源与打包图标（.ico）
│  └─ defaults/ldodns.toml    # 内嵌默认配置（含 theme = "light"）
├─ release/                   # 发布脚本与 release/README.md，只保留 Windows 需要的部分
│  ├─ README.md               # LDoDNS 的单平台发布说明
│  ├─ common/                 # version.mjs、config.mjs、source.mjs、update-signing.mjs、sign-updates.mjs、collect-assets.mjs、publish.mjs
│  └─ windows/                # installer.nsi、package.ps1、sign.ps1、signpath.ps1、verify.ps1（无 installer.wxs）
├─ docs/implementation-plan.md
```

**目录边界**：

- `crates/` 按职责拆分，可执行入口只调用 app crate，`*-version` 从根 `VERSION` 嵌入，业务逻辑集中在 core/service/proxy/update；`xtask` 只提供 `icons` 与 `windows-appcast` 子命令。
- `release/` 只包含 `common/` 发布辅助脚本与 `windows/` 的 NSIS、签名、校验脚本，不包含 MSI 安装脚本、便携版说明或跨平台发布目录；`release/common/` 不含 `servers.mjs`。
- `.github/` 只保留 CI 与 Windows x64 发布流程，`release.yml` 只包含 `prepare → windows-x64 → publish`。
- 不建立 `release/macos`、`release/linux`、macOS/Linux/Arch 的 workflow、`vendor/egui-winit`，也不包含 Unix 专用 `helper_ipc.rs` / `run_privileged_helper`。

### 3.2 crate 职责与依赖方向

`ldodns → ldodns-app → {ldodns-service, ldodns-update, ldodns-core, ldodns-version}`；`ldodns-service → {ldodns-proxy, ldodns-core, ldodns-platform}`；`ldodns-update → {ldodns-core, ldodns-version}`；`ldodns-core → ldodns-platform`；`ldodns-platform`、`ldodns-proxy`、`ldodns-version` 为叶子（platform 是唯一直接依赖 Windows 系统 API 与系统目录解析的 crate，不反向依赖 core，避免成环）。

| crate | 职责 | 说明 |
| --- | --- | --- |
| `ldodns` | `main.rs` 调 `ldodns_app::run()`；`build.rs` 写 Windows 图标、version info 与 `requireAdministrator` 清单 | `windows_subsystem = "windows"` |
| `ldodns-app` | `LdodnsApp`（cpui App）、页面、标题栏、主题、托盘、单实例、动作线程、日志/状态轮询、clap CLI、更新 UI | 依赖 `cpui`、`cpui-desktop`、`clap` |
| `ldodns-service` | `resolve_paths`、`init_config`、`setup`、`helper_start/stop`、`run_foreground`（daemon）、`status`、`clean_hosts`、`apply_hosts_only`、`backup_hosts`、`restore_hosts`、`uninstall_certificate`、`cleanup`、UI lease watchdog | 仅 Windows 实现 |
| `ldodns-proxy` | `run_proxy`：监听、TLS 终止、DoH JSON（HTTPS/SVCB）、ECH 解析/编码、`dns_hosts` 覆盖、`edge_node` 覆盖、解析缓存与 TTL、fake SNI、上游 h2 池、头过滤 | 与平台无关 |
| `ldodns-core` | `AppConfig`（含 `theme`）、路径（默认 `%ProgramData%\LDoDNS`）、状态/租约/窗口位置、日志、hosts 渲染与备份（Windows 分支）、证书生成 | 见 5.1 |
| `ldodns-platform` | 提权判定（fltmc）、证书信任（`Cert:\LocalMachine\Root`）、DNS 缓存刷新、进程管理（toolhelp 查子进程、MoveFileExW 替换）、全机文件锁（`instance.lock` + `LockFileEx`）、自启（`schtasks`）、快捷方式、CLI stdio（AttachConsole） | 依赖 `windows-sys` |
| `ldodns-update` | appcast 解析、版本比较、Ed25519 验签、下载、Windows 投递（`ldodns-installation` 标记判定、update.ps1） | 见第 6 节 |
| `ldodns-version` | 嵌入 `VERSION` | 编译期常量 |
| `xtask` | `icons`、`windows-appcast` | 仅保留项目需要的子命令 |

图标由 `ldodns-app` 用 `cpui::Bitmap` 加载。

### 3.3 workspace 设置

- `Cargo.toml`：`resolver = "3"`、`members = ["crates/*", "xtask"]`、`default-members = ["crates/ldodns"]`；`[workspace.package]` 为 `edition = "2024"`、`rust-version = "1.89"`、`publish = false`；不写 `license`、`repository`、`homepage`。
- `rust-toolchain.toml`：`channel = "1.99.1"`、`profile = "minimal"`、`components = ["rustfmt", "clippy"]`；`.github/actions/build-setup` 从该文件读取工具链版本；`rust-version = "1.89"` 是最低支持声明，两者并存。
- `rustfmt.toml` 只写 `edition = "2024"`；`clippy.toml` 配 `doc-valid-idents` 与 `disallowed-methods`（禁用 `std::fs::canonicalize` / `Path::canonicalize`，统一使用 `ldodns_core::paths::canonicalize` 去掉 Windows `\\?\` 前缀）。
- `.cargo/config.toml`：`[alias] xtask = "run --package xtask --"`；Windows MSVC 目标 `rustflags = ["-C", "target-feature=+crt-static"]`。
- `[workspace.lints]`：
  - `[workspace.lints.rust]`：`unsafe_code = "deny"`、`missing_docs = "warn"`；
  - `[workspace.lints.rustdoc]`：`broken_intra_doc_links = "warn"`、`private_intra_doc_links = "warn"`；
  - `[workspace.lints.clippy]`：`dbg_macro`、`todo`、`missing_errors_doc`、`missing_panics_doc`、`missing_safety_doc`、`undocumented_unsafe_blocks`、`doc_markdown` 全 `"warn"`。
  - 各成员 crate 的 `Cargo.toml` 写 `[lints] workspace = true` 接入这些 lint；只有 `ldodns-platform` 在 crate 根 `#![allow(unsafe_code)]`，每个 `unsafe` 块写 `SAFETY:` 注释，其他 crate 违约即编译失败。
- Profile：`[profile.release]` 为 `opt-level = 2`、`lto = "fat"`、`codegen-units = 1`、`strip = true`、`panic = "abort"`；依赖 `opt-level = "s"`，`cpui-render`、`ring`/`rustls`、`tokio`、`hyper`、`regex` 单独 `opt-level = 2`；`dev.package."*"` 开 `opt-level = 2`，`[profile.dev]` 用 `debug = "line-tables-only"`。
- 依赖：`cpui = { version = "=0.4.3", features = ["png", "jpeg"] }`、`cpui-desktop = "=0.4.3"`（Windows 下提供 `Tray`/`SingleInstance`）；`windows-sys = "0.61"`（`platform.rs`/`state.rs` 按它写）、`winresource = "0.1"`（`build.rs` 使用）、`ed25519-dalek = "2"`、`sha2 = "0.10"`；其余 Windows 端业务依赖保持现有版本。不使用 `eframe`、`tray-icon`、`ksni`、`objc`、`fontdb`、`vendor/egui-winit`、`libc`（Unix 专用）。

### 3.4 代码风格

- **模块与文件组织**：逻辑放在拥有它的 crate（3.2）；`ldodns-platform` 是唯一直接调 Windows API 的 crate，其他 crate 不做 `#[cfg(windows)]` 分支堆叠（仅保留 Windows 实现，不包含 Unix 分支）。模块采用 **`foo.rs` + 同级 `foo/` 目录**写法，不用 `foo/mod.rs`；测试放同级 `tests.rs`，以 `#[cfg(test)] mod tests;` 挂载。
- **注释与文档**：每个文件/模块开头写 `//!` 模块说明；所有 public 项写 `///` 文档；注释用正式、中性中文，折到 100 列，描述“做什么/为什么”，不写变更历史。`missing_docs`、`missing_errors_doc`、`missing_panics_doc` 纳入 lint。
- **错误处理**：业务边界保留 `anyhow::Result`；app/UI/update 边界把错误转为用户可读中文文案，不把底层错误类型泄露给界面，不 `panic!`、不对用户输入/系统调用结果 `unwrap()`（测试可 `expect`）；错误日志写 `runtime/operations.log` / `update/install-error.log`。
- **依赖与取舍**：依赖保持精简，新增依赖必须有明确必要，并按体积和启动成本衡量；不提前抽象、不做兼容层；不引入未使用的 feature。`unsafe`、`dbg!`、`todo!` 规则见 3.3。
- **测试风格**：只测有意义的行为（公共 API、错误、状态迁移、持久化、升级/安装契约、回归），不测颜色/动画/布局外观；每个功能最多一两个聚焦测试，优先覆盖数据丢失、写错目标、状态损坏；测试文件与模块同目录 `tests.rs` 或 crate `tests/`；用后清理临时目录。真机视觉/托盘/DPI/响应式走验收清单，不写成脆弱的 UI 测试。
- **本地检查命令**：
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - PowerShell：`$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --workspace --no-deps`
  - Windows 上 `cargo test --workspace --locked --no-fail-fast`
- **版本与分支约定**：`dev` 为日常开发分支，`main` 只放已发布代码；要发版时改 `VERSION` 提 PR 合入 `main`，由 `release-tag.yml` 创建 `v<version>` 标签并触发 `release.yml` 构建、生成 draft Release，人工核对后发布。各 crate 不写 `version`，`ldodns-version` 从根 `VERSION` 嵌入，改 `VERSION` 不触发全量重编译。

## 4. GUI（cpui）

> 本节所有 API 均按 **cpui 0.4.3 与 cpui-desktop 0.4.3 的发布源码**核对（本机 cargo registry 的 `cpui-0.4.3`、`cpui-desktop-0.4.3` crate 解包）；官网教程可能滞后，以发布源码为准。依赖版本写死 `=0.4.3`（0.x 语义，升级补丁版前先重读源码差异）。

### 4.1 生命周期

- `main` **先 clap 解析**；`init-config`/`setup`/`run`/`start`/`stop`/`status`/`daemon`/`helper-*` 等 CLI 子命令直接执行，**不碰单实例/全机 GUI 锁**（否则 GUI 在托盘时 `ldodns status` 会被转交并静默退出）。
- 只有 GUI 路径（无子命令 / `gui` / `--autostart`）先 `cpui_desktop::SingleInstance::acquire("io.linuxdo.ldodns")`：`Forwarded` 直接退出（同用户已有 GUI，已激活其窗口）；`Held` 再在 `%ProgramData%\LDoDNS\runtime\instance.lock` 上取全机独占锁（`LockFileEx`，`LOCKFILE_FAIL_IMMEDIATELY`），取不到说明**另一个 Windows 用户会话**已有 LDoDNS，弹系统消息框「LDoDNS 已在本机其他用户下运行」后退出；`Err(_)`（如已有实例挂起、或环境异常）弹系统消息框「已有 LDoDNS 实例未响应」后退出，不 panic、不起第二个实例。全机锁句柄持有到进程退出（进程崩溃时系统自动释放）。`update` 里 `instance.wake_with(app.waker())`，遍历 `activations()`：若 `app.windows()` 不含 `MAIN` 先 `app.open_window(Window::MAIN, options)`，再 `app.focus_window_with_token(Window::MAIN, activation.activation_token())`（`focus_window` 会取消隐藏并恢复最小化，见 runner `focus`）。因为 exe 清单是 `requireAdministrator`，所有 GUI 启动路径都是提权进程，不会出现 cpui-desktop 文档里的「提权实例 + 普通进程 → `Error::Unreachable`」权限错配。
- `cpui::run_in_background(Options::new("LDoDNS").app_id("io.linuxdo.ldodns").locale(Locale::zh_cn()), LdodnsApp::new(...))`，`App::update` 首帧用 `started` 标志保证只调一次 `app.open_window(Window::MAIN, options)`。源码 `run_in_background` 与 `run` 的差别只是不先开窗、不替 App 决定退出：`Runner` 从不自行退出，`App::update` 的默认实现才是"无窗口即 quit"，我们重写后只在显式 `app.quit()` 时退出。
- **`App::update` 用显式状态机**：`started`（只开一次窗）、`pending_quit`（需要退出时置位，`update` 末尾见 `pending_quit` 调 `app.quit()`）。窗口关闭后 runner 会调 `update`（`runner.rs:802-806`），届时**不重开窗口**、只按 `pending_quit` 决定退出；不靠 `app.windows().is_empty()` 推断（此时必然为空）。
- **窗口尺寸与响应式布局**：单窗口，`Options::resizable(true)`、`min_size(620, 420)`、`decorations(false)`；页面 `Launcher` 默认 620×420、`Details` 默认 760×520，切换时 `ui.set_window_size` 设默认尺寸，**两个页面都允许用户自由拖大/拖大后保持**。布局不按固定像素写死：启动器内容列居中并设最大宽度，空间变宽时卡片横向自适应、按钮组自动换行；详情页内容纵向 `ScrollArea`，卡片/文本行随宽度伸缩，日志列表 `.fill()` 占满剩余高度。界面按 cpui 组件重新设计。`ui.window_position()` 写回 `ui-window.json`，启动时恢复并 clamp 到当前可见显示器工作区内（多显示器拔插/DPI 变化不丢窗）。
- **主题**：默认**浅色**，可切换深色/浅色。`ldodns.toml` 新增 `theme = "light" | "dark"`（默认 `"light"`）；启动时读配置，`Options::themes(light_tokens(), dark_tokens()).appearance(浅色 Light / 深色 Dark)`，两套自定义令牌（深色采用底色 `#161A20`、卡片 `#1A1E24`、描边 `#323840`、强调 `#F3B34A`；浅色另做一套同风格令牌）。界面切换时 `ui.set_appearance(Appearance::Light/Dark)` 立即生效并写回配置，不重启。不用 `Appearance::System`（不做跟随系统）。字体使用 cpui 系统字体，不内嵌 CJK 字体。
- 标题栏自绘（`decorations(false)`），只有 − 和 ×，**没有最大化按钮**，所以没有 Win11 悬停最大化按钮的贴靠布局（Snap Layouts）。这不是框架限制：cpui 0.4.3 的 `Element::maximize_button()` 对应 `HTMAXBUTTON`，以后若要加最大化按钮，贴靠布局原生可用。

### 4.2 关闭、最小化与退出（Windows）

| 动作 | 行为 |
| --- | --- |
| 标题栏 | 自绘 `decorations(false)`，只有两个控件：−（最小化到任务栏）、×（关闭到托盘），不提供额外的隐藏按钮 |
| 关闭（× / Alt+F4 / 任务栏「关闭窗口」） | `close_requested` 置 `pending_hide` 返回 `false`；cpui 随后只 `view.redraw()`、不调 `update`，所以在下一帧 `App::ui` 开头 `if take(pending_hide) { ui.hide_window() }` 完成隐藏，窗口从任务栏消失，加速不断 |
| 最小化（−） | `ui.minimize_window()`，**进任务栏，不进托盘**；Win+↓、任务栏右键「最小化」同样是系统最小化停在任务栏，点任务栏恢复 |
| 重新打开窗口 | 托盘左键（`TrayEvent::Clicked`）或菜单「打开主窗口」→ `app.focus_window(MAIN)`（会取消隐藏/恢复最小化）；任务栏图标点击恢复最小化窗口 |
| 真正退出 | **只有**托盘右键菜单「退出程序」→ `app.quit()`（升级时由更新流程主动退出，见第 6 节）；退出后 GUI 进程结束 → 租约线程停止 → daemon 在 8 秒租约过期后自动停服并恢复 hosts |

实现要点（括号内为 0.4.3 源码位置，便于升级时复核）：

- **关闭不能靠 `update` 收尾**：源码 `app/runner.rs::window_event(WindowEvent::CloseRequested)` 在 `close_if_agreed` 返回 `false` 时不调 `update`，只 `view.redraw()`；`close_requested` 本身也拿不到 `Ui`/`AppControl`。所以设 `pending_hide` 标志并返回 `false`，等 redraw 触发的下一帧 `App::ui` 里 `ui.hide_window()`（`Ui::hide_window` 写进 `FrameOutput`，runner 的 `apply` 再调 `platform::hide_window`）。× 按钮走 `ui.request_close()`（与 Alt+F4、任务栏「关闭窗口」同一路径），不要直接 `hide_window`，否则后两者会绕过策略。
- **托盘不可用时**（`Tray::new` 返回 `Unavailable`，正常交互式桌面不会发生）：`close_requested` 置 `pending_quit` 并返回 `true`，窗口移除后 runner 调 `update`，由 `update` 调 `app.quit()`；− 仍是 `ui.minimize_window()`。
- **退出与 daemon**：普通托盘退出前不调 `helper_stop`，GUI 退出时若自己持有租约则 `clear_ui_lease`，daemon watchdog 轮询间隔 2 秒、租约缺失满 8 秒即停代理、恢复 hosts 并退出。**升级路径例外**：GUI 已是管理员，升级前直接同步 `helper_stop` 立即停服并恢复 hosts（第 6 节），不等待租约。

### 4.3 托盘（cpui-desktop）

- 在 `App::update` 主线程创建 `Tray::new("io.linuxdo.ldodns", &icon)`（持有在 App 内），`tray.wake_with(app.waker())`，`tray.set_tooltip("LDoDNS")`，`tray.set_menu(&TrayMenu::new().item(TrayItem::new("open", "打开主窗口")).separator().item(TrayItem::new("quit", "退出程序")))`（菜单是描述式的，状态变化要重新 `set_menu`；「打开主窗口」是兜底入口，见 4.2）。
- 事件循环：`tray.events()` 产 `TrayEvent::Clicked` / `TrayEvent::Menu(id)`（`Menu` 的 id 是 `String`，枚举 `#[non_exhaustive]`，match 要有 `_ =>`）→ `open` 与 `Clicked`：`app.focus_window(MAIN)`；`quit` → `app.quit()`。Windows 左键（`NIN_SELECT`/`NIN_KEYSELECT`）才推 `Clicked`、右键才开菜单。
- **图标没有显示/隐藏开关**：0.4.3 的 `Tray` 公开方法只有 `new`、`set_icon`、`set_tooltip`、`set_menu`、`wake_with`、`events`，`Drop` 即移除图标。图标创建即常显，进程在图标就在。
- Windows 托盘实现处理了 `TaskbarCreated`（资源管理器重启后自动重新注册图标），不会出现"窗口隐藏了、托盘没了"的僵尸状态。
- 不提供 `run_tray_shell`、`spawn_tray_shell`、`TrayShell` 子命令、`--tray-ready-file` 或窗口句柄恢复函数。

### 4.4 界面组件（cpui 重新设计，响应式）

> 按 cpui 能力独立设计界面，信息项与禁用规则完整覆盖，视觉和布局以响应式、可拖大为准。

| 位置 | cpui 设计 |
| --- | --- |
| 整体布局 | 首页中央只放一个自绘大圆按钮（开始/停止加速），右下角只保留信息与齿轮两个无边框纯图标入口（不显示文字或按钮底框，悬停仅轻微底色）；详情页（状态/维护/日志）与设置页（网络/系统/关于更新）独立成页、各自滚动，使用 iOS 风格分组圆角卡片（分组小标题 + 等宽行 + 左缩进分隔线 + 右侧统一控件/右箭头），子页面顶部标题栏左侧 logo 位替换为液态玻璃圆形返回按钮、页面标题（“详情”/“设置”）在标题栏水平居中；操作通知/Toast 固定在内容区右上角；窗口拖大/拖小时按钮保持居中、卡片自适应 |
| 标题栏 | `decorations(false)` + 左侧品牌 + 右侧自绘 −/×；不放页面切换导航 |
| 首页大按钮 | 自绘径向渐变圆盘（未加速暖橙、加速中薄荷绿，含光晕与玻璃高光）；按钮下方只留一行极简状态（未加速 / 加速中 · PID / 错误） |
| 开始 / 停止加速 | 大按钮按状态切换文案与图标；停止仍弹 `alert_dialog("confirm-stop", ...)` 确认 |
| 恢复 hosts / 彻底恢复 | 按钮 + `alert_dialog`；结果 `ui.toast(...)` |
| 状态与最近日志 | `ui.list(行数).row_height(20).fill().show(...)` + `ui.text().mono()`；仅 mtime 变化时重读尾部 |
| DoH / 上游 / 域名接管范围 / 证书预览 | `field` 或 `row` + `text().muted()`；列表用 `badge` |
| 主配置路径、当前边缘 | `ui.rich_text`（`.selectable()`）或 `copy_text` 按钮 |
| 边缘节点输入 + 保存/清空 | `ui.text_input(&mut edge_node)` + `field("边缘节点").error(...)`，`button("保存")` / `button("清空")`；加速中 `disabled(true)` |
| IPv4/IPv6 优先级 | `ui.switch(&mut prefer_ipv6, "优先 IPv6")`，加速中禁用 |
| 开机自启 | `ui.switch(&mut autostart, "开机自动启动加速")` |
| 主题切换 | 设置页「外观」：浅色 / 深色 二选一（默认浅色），切换即 `ui.set_appearance` 并写回 `ldodns.toml` |
| 工具信息 / 关于 | 设置页「关于」卡片 + 版本号 + 「检查更新」与更新状态；自动检查发现新版本时首页左下角出现紧凑更新胶囊（与详情/设置入口同一底部区域）（见第 6 节） |
| 忙碌状态 | `button().loading(busy).disabled(busy)`，整页 `container().disabled(busy)` |

### 4.5 后台任务与刷新

- 开始/停止：确认后在工作线程里调 `ldodns_service::helper_start` / `helper_stop`（进程已是管理员，直接执行，无 UAC），结果经通道 + `waker.wake()` 回 UI；`App::update` 里 `try_recv` 更新状态、发 toast。不阻塞 UI 线程。
- 轮询：窗口可见时 `ui.request_repaint_after(1s)` 调 `state::refresh` 校正已死 PID；`operations.log` 按 mtime 增量读取；窗口隐藏时不请求重绘。
- **UI 租约心跳不与重绘绑定，但只在持有租约时运行**：仅当用户点「开始加速」先 `touch_ui_lease`，或启动时发现已有 `ui-lease.json` 且 daemon 在运行而接管时，才启动独立心跳线程每 2 秒 `touch_ui_lease`，窗口隐藏或最小化照常运行；未持有租约的 GUI 不写租约文件。这样不会出现「开一下 GUI 又关掉，把 CLI `ldodns start` 起的 daemon 在 8 秒后停掉」。
- 自启、边缘节点保存、主题写回等同步小操作同样放工作线程。
- 动作：`cpui::actions!` 声明 `start`、`stop`、`show`、`quit`，按钮 `.action(...)` 绑定。

## 5. 核心实现细则

### 5.1 标识与数据路径

| 项 | 取值 |
| --- | --- |
| 包/命令/图标/标题 | `ldodns`、LDoDNS |
| 证书主题默认 | `LDoDNS Root CA` |
| hosts 标记块 | `# >>> ldodns >>>`（结束标记同理） |
| 配置/数据目录与文件 | 默认统一在 **`%ProgramData%\LDoDNS`**（全机共享，多用户同一份配置/证书/runtime/update）：`ldodns.toml`、`.version`、`certs/`、`runtime/`、`update/`；`--config` 显式覆盖时数据目录按同级规则确定（配置在 `config` 目录则用同级 `data`，否则与配置同目录） |
| 配置文件、证书、临时文件、快捷方式 | `ldodns-root-ca.crt`、`ldodns-server.crt/.key`、`ldodns-domains.sha256`、`ldodns.toml`、`hosts.ldodns.tmp`、`ldodns.pid`；快捷方式与 Run 注册表值统一使用 LDoDNS 命名 |
| PID 文件 | `ldodns.pid` |
| 自启 | Windows 计划任务 `LDoDNS` |
| 配置版本标记 | 独立配置 schema 常量 `CONFIG_SCHEMA_VERSION = 1`，与 `VERSION` 解耦；只在配置结构变化时递增。升级不重写 `ldodns.toml`，缺失字段按 serde 默认值加载、不写盘；文件缺少标记但能解析时补写标记而不是覆盖 |
| GUI 配置字段 | `theme = "light"`（`light` / `dark`，默认 `light`）；`AppConfig` 加 `#[serde(default)]` 字段，默认配置显式写入 |

- **首次启动初始化**：在 `%ProgramData%\LDoDNS` 按默认值生成 `ldodns.toml` 与配置标记（安装器已建目录并设 ACL）。
- 默认配置包含 `listen_host`、80/443、上游 `https://linux.do` 等字段。

### 5.2 Windows 平台实现要点

- 提权：`fltmc` 判提权、`ShellExecuteExW "runas"` 兜底（manifest 已管理员，正常不触发；保留给手工降权场景的兜底路径）。
- CLI stdio：`prepare_windows_cli_stdio`（AttachConsole + CONIN$/CONOUT$），输出用 `println!`。
- 证书信任：PowerShell `Import-Certificate` → `Cert:\LocalMachine\Root`；`uninstall_certificate`。
- hosts 读写：Windows 分支（系统 hosts 路径、属性处理、`hosts.backup(.json)` 基线、原子替换）。
- 自启：`schtasks` 计划任务（`/rl HIGHEST` 启动 `--autostart gui`，登录自启无 UAC）；动作里的 `--config` 指向共享的 `%ProgramData%\LDoDNS\ldodns.toml`。计划任务是每机器同名任务，由最近在界面开启自启的管理员账户拥有并在其登录时触发（共享配置里只有一个 `autostart` 值）；提权重跑逻辑保留为兜底。
- 网络与进程：`ipconfig /flushdns`、toolhelp 查找子进程 PID、`MoveFileExW` 原子替换重试。
- 路径规范化：在 `ldodns-core::paths` 提供去 `\\?\` 前缀的 `canonicalize`，全 workspace 禁用 `std::fs::canonicalize` / `Path::canonicalize`（`clippy.toml` 的 `disallowed-methods`），避免 NSIS 的 `/D=`、`schtasks`、快捷方式参数拿到扩展长度路径。
- 界面辅助：`update_windows_shortcuts_for_exe`（开始菜单/桌面快捷方式随安装目录更新）。

### 5.3 CLI 子命令（`ldodns`，均需管理员，从普通终端调用会弹 UAC）

| 子命令 | 行为 |
| --- | --- |
| 无参 / `gui` | 打开主窗口 |
| `init-config`、`setup`、`run`、`start`、`stop`、`status`、`clean-hosts`、`apply-hosts`、`backup-hosts`、`restore-hosts`、`uninstall-cert`、`cleanup`、`enable-autostart`、`disable-autostart`、`--config`、`--autostart` | 支持；`--autostart` 同时用于计划任务和升级后恢复加速 |
| 隐藏：`config-json`、`helper-start`、`helper-stop`、`daemon` | 内部使用 |
| 隐藏：`tray-shell`、`--tray-ready-file` | 不提供（cpui-desktop 单进程托盘） |
| 隐藏：`privileged-helper` | 不提供（Unix 专用） |

## 6. 应用内升级

### 6.1 机制

| 环节 | 做法 |
| --- | --- |
| 检查与状态机 | `ldodns-update/src/lib.rs`：构建期 `LDODNS_UPDATE_CHANNELS`、`LDODNS_UPDATE_PUBLIC_KEY` 同时存在才启用；启动后 `FIRST_CHECK=5s`、`CHECK_INTERVAL=24h`、每 `CHECK_POLL=10min` 按系统时钟复查；feed 超时 15s、下载超时 1800s、进度轮询 200ms；检查失败静默；发现新版本时提示在启动器顶部 + 工具信息 |
| 更新包格式 | Sparkle appcast XML + 末尾 `<!-- sparkle-signatures: … edSignature / length -->`；`ed25519-dalek` 校验整包签名；`xtask` 的 `feed.rs`（`windows-appcast`）与 `release/common/update-signing.mjs` 生成/校验；`xtask` 只保留 Windows 分支；appcast 文件固定 `appcast-windows.xml`，产物固定 `LDoDNS-<version>-windows-x64-setup.exe` |
| 安装态判定 | `ldodns-update/src/installer.rs::kind_at` 读 exe 同目录 `ldodns-installation`（`nsis`）；无标记视为未安装，不检查更新；只支持 NSIS，不处理 MSI |
| 下载与核对 | `ldodns-update/src/installer.rs::prepare` 下载到 `%ProgramData%\LDoDNS\update\LDoDNS-<version>-windows-x64-setup.exe`，核对长度与 Ed25519 签名，记录 SHA-256；下载使用 `reqwest`（rustls，跟随 302）；启动安装脚本用 `powershell.exe -NoProfile -NonInteractive -Command`（不写 `-ExecutionPolicy Bypass`），参数走环境变量 `LDODNS_UPDATE_*`，`CREATE_NO_WINDOW` 启动 |
| 退出后安装 | `ldodns-update/src/installer/update.ps1`：等父进程退出 → 最多等 30 秒所有 `ldodns.exe` 退出 → 以只读共享重新打开安装包并复核 SHA-256 → 记录 exe 哈希 → 静默安装 `/S /D=<目录>`（`/D=` 最后且不加引号）→ 接受退出码 `0/1641/3010` → 主程序哈希必须变化（未变化算失败）→ 仅当升级前在加速时置 `RELAUNCH=1` 并以 `--autostart` 重启，否则正常启动不恢复加速；安装脚本由管理员 GUI 启动，已提权，不需要 `RunAs` |
| 失败行为 | 写 `update/install-error.log` + 原生 MessageBox 显示“自动安装失败，请手动运行已下载安装包：<完整路径>”，保留安装包，**不自动回退拉起当前版本**（用户手动双击安装）；安装包已在 `%ProgramData%\LDoDNS\update`，手动双击走正常安装器（管理员 UAC 一次）完成安装 |
| 安装器 | `release/windows/installer.nsi`：NSIS 页面结构（不含 License 页、文件关联/右键组件），完成页「运行 LDoDNS」复选框**默认勾选**；每机器管理员 `RequestExecutionLevel admin`、装 `%ProgramFiles%\LDoDNS`、写 HKLM、创建 ProgramData ACL、等待逻辑 `helper-stop` + 结束进程、卸载清理；不带 `LICENSE`/`NOTICE` |
| 发布链 | `.github/workflows/release-tag.yml` → `release.yml` → `release-prepare.yml` + `release-windows.yml` → `release/common/{config,source,sign-updates,collect-assets,publish}.mjs`；draft release 人工发布；`release/README.md` 记录流程；只含 Windows x64，通道为 GitHub `releases/latest/download`，只 stable；保留 `SOURCE_SHA` 校验、draft 组装与 `SHA256SUMS` |

- **版本**：仓库根 `VERSION`，`ldodns-version` 编译期嵌入；crate 版本不随发布变化。
- **构建期注入**：`release/common/config.mjs` 输出 `LDODNS_UPDATE_CHANNELS`、`LDODNS_UPDATE_PUBLIC_KEY` 到 `GITHUB_ENV`；`ldodns-update` 用 `option_env!` 读取，两者都有才启用。
- **通道（GitHub Releases）**：`config.mjs` 的 `channelBase` 直接返回 `https://github.com/chencn/LDoDNS/releases/latest/download`，构建期注入 `LDODNS_UPDATE_CHANNELS=stable=<该地址>`。app 拼 `{base}/appcast-windows.xml` 拉取，appcast 里的 `enclosure url` 是 `{base}/LDoDNS-<version>-windows-x64-setup.exe`；`latest` 会 302 到对象存储，HTTP 客户端跟随重定向即可。
- **只做 stable 一条通道，不带 beta**：GitHub 的 `releases/latest` 只认最新一个"已发布且非预发布"的 release，预发布 release 的资产取不到。`VERSION` 只允许 `X.Y.Z`，release 一律不带 `--prerelease`。将来真要 beta，再挂一个固定 tag `beta` 的预发布 release，把 base 换成 `.../releases/download/beta` 即可，app 侧不用改。
- **仓库必须公开**：`releases/latest/download/...` 匿名可读，私有仓库的资产匿名下载会 404，应用内更新直接失效。
- **首发前无 release**：首次发布前 `latest/download` 404，更新检查按"失败不提示"静默跳过，不需要特判。
- **appcast 与安装包同 release**：appcast 读的是 latest，里面链接也指向 latest，两者天然指向同一版本；发版时把 appcast 和安装包放进同一个 release。
- **appcast**：Sparkle 格式 + 末尾 `<!-- sparkle-signatures: … edSignature / length -->` 签名块，验签范围是 `length` 之前的字节。
- **时机与交互（不做“下次启动静默更新”）**：启动后 5 秒首检，之后每 24 小时（每 10 分钟校时，覆盖睡眠恢复）；失败不提示。发现新版本时在启动器页顶部/标题栏显示更新提示，详情页「工具信息」有「检查更新」：用户点击提示后才下载（带进度），核对长度、Ed25519 签名并计算 SHA-256；核对完成后提示「重启并更新」，用户确认才退出安装。不自动在后台替换，也不在下次启动偷偷安装。
- **验签与安装标记**：安装包旁写 `ldodns-installation`（内容 `nsis`），安装器写入、卸载删除；`ldodns-update` 只在该文件存在时认定是 NSIS 安装态并发起更新（否则视为未安装/便携，不检查更新）。

### 6.2 Windows 投递（管理员安装流程，全程无额外 UAC）

| 项 | 做法 |
| --- | --- |
| 安装位置 | 程序每机器安装到 `%ProgramFiles%\LDoDNS`；NSIS `RequestExecutionLevel admin`、`SetShellVarContext all`；安装器创建 `%ProgramData%\LDoDNS`，用 `icacls` 收窄 ACL：根目录及 `certs/`、`runtime/` 仅 `Administrators` 与 `SYSTEM` 完全控制（普通 `Users` 仅保留遍历不列目录，读不到 CA 私钥），`update/` 子目录显式授予 `Users` 只读（便于升级失败后手动双击安装包）；卸载信息写 `HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\LDoDNS`，安装路径写 `HKLM\Software\linuxdo\ldodns`；安装器写 `ldodns-installation`（`nsis`），卸载删除 |
| 下载与保留 | 下载并验签的完整安装包保存到 `%ProgramData%\LDoDNS\update\LDoDNS-<version>-windows-x64-setup.exe`（权限允许 `Users` 只读）；自动安装成功后在下一次应用启动时清理已下载的安装包，卸载时删除整个 `update/`，失败时保留给用户手动安装 |
| 停加速 | GUI 已是管理员：用户确认「重启并更新」后，**先记录当前是否在加速（`was_running`）→ 直接同步调用 `helper_stop`** 停 daemon、恢复 hosts（无 UAC；失败则中止升级并提示，不退出 GUI）→ 启动独立 `update.ps1`（detached）→ `app.quit()` 退出 GUI。顺序不能反（先退 GUI 就没人拉起安装器）。不再依赖 8 秒租约等待（租约 watchdog 仅作崩溃/强杀兜底） |
| 安装脚本 | `update.ps1`：以 `powershell.exe -NoProfile -NonInteractive -Command <内嵌脚本>` 运行、参数用环境变量 `LDODNS_UPDATE_*` 传递（不用 `-ExecutionPolicy Bypass` 脚本文件，避免被杀软规则拦）。等 GUI 退出 → 最多等 30 秒所有 `ldodns.exe` 进程退出（正常 `helper_stop` 后应很快）→ 以只读共享句柄复核安装包 SHA-256 → 运行 `LDoDNS-<version>-windows-x64-setup.exe /S /D=<安装目录>`（`/D=` 必须是最后一个参数且不加引号）→ 检查退出码（接受 `0`、`1641`、`3010`）与主程序哈希变化（未变化算失败）→ 用 `--autostart`（仅当 `was_running=true`）重启新版本。**失败处理**：写 `update/install-error.log`，并用 `System.Windows.Forms.MessageBox`（`powershell.exe` 自带 .NET Framework WinForms）提示“自动安装失败，请手动运行已下载的安装包：<路径>”，**不自动回退拉起当前版本、不删除安装包**；用户手动双击该安装包走正常安装器（管理员 UAC 一次）完成安装 |
| 升级后 | **按升级前状态恢复**：升级前加速在跑 → 新版本带 `--autostart` 启动，自动执行 `helper_start`（管理员，无 UAC）恢复「加速中」；升级前已停止 → 正常启动，保持停止 |
| 手动双击安装器覆盖运行中的程序 | 安装器已是管理员；`installer.nsi` 不使用 `CloseMainWindow`（Windows 发 WM_CLOSE 只会让 LDoDNS 隐藏到托盘、进程和租约都还在）。改为：检测同目录 `ldodns.exe` 在运行（含其他 Windows 用户的 elevated 实例）→ 先记录是否在加速，再调 `ldodns.exe helper-stop`（操作共享状态，停 daemon、恢复 hosts，失败则中止安装并提示）→ 结束同目录剩余 GUI 进程（只限 `$INSTDIR\ldodns.exe`）→ 再覆盖安装。交互安装结束可重新启动；若原在加速，则以 `--autostart` 启动恢复 |
| 卸载器 | **卸载删除用户数据**：卸载本身 `RequestExecutionLevel admin`；检测到同目录进程运行先 `helper-stop` + 结束进程；恢复 hosts（若仍被接管）、删除 `LDoDNS` 计划任务、卸载 `LDoDNS Root CA` 根证书、删除 `%ProgramData%\LDoDNS`（含 `ldodns.toml`、`.version`、`certs/`、`runtime/`、`update/`）、删除安装目录/快捷方式与 `ldodns-installation` 标记、清理 HKLM 注册表项。升级覆盖安装走“升级”路径，不执行卸载清理（保留数据） |

- **升级失败可手动安装**：安装包在用户点「重启并更新」前已完整下载并验签，所以自动安装失败时无需重新下载；MessageBox 明确给出 `%ProgramData%\LDoDNS\update\...setup.exe` 路径，用户双击手动安装即可。
- 不带 `LICENSE`/`NOTICE`（本项目无协议、不带 LICENSE）。

- **Windows 只发 NSIS EXE，不做 MSI**：不提供 `release/windows/installer.wxs`；`collect-assets.mjs` 只收集 NSIS 安装包；升级判定只会出现 `installer="nsis"` 一种。

## 7. 发版

### 7.1 版本规则

发版 = 改一行 `VERSION` 合入 `main`：`release-tag.yml` 建附注标签 `v<version>` 并 `workflow_dispatch` 触发 `release.yml`；版本已存在标签则 push 失败（PR 的 “Release version” 检查提前拦截）。版本从 **`1.0.0`** 起，格式固定 `X.Y.Z`（不带预发布后缀，见 6.1）。

### 7.2 构建目标与产物

构建目标只保留 Windows x64 NSIS，不包含 portable、MSI、windows-arm64、macOS、Linux：

| 目标 | Runner | 产物（前缀 `LDoDNS-<version>-`） | appcast |
| --- | --- | --- | --- |
| Windows x64 | `windows-2022` | `LDoDNS-<version>-windows-x64-setup.exe`（NSIS 每机器安装，管理员权限） | `appcast-windows.xml` |

- 另出 `SHA256SUMS`。共 1 个目标、1 个安装包 + 1 个 appcast + 校验和；不发便携版、MSI、Windows arm64、Windows x86。
- 产物文件名与标签里不出现 `+`、空格等 GitHub 会改写或需要转义的字符。
- workflow 与脚本只覆盖 Windows x64：`release.yml` 只保留 Windows x64 job；`release-windows.yml` 使用 LDoDNS 的产品名、路径、环境变量前缀与产物名；不包含 macOS/Linux 的 workflow、`release/macos`、`release/linux`、`xtask sparkle`。

### 7.3 Secrets 与通道

| 名称 | 必需 | 用途 |
| --- | --- | --- |
| `LDODNS_UPDATE_PRIVATE_KEY` | 是 | base64 的 32 字节 Ed25519 种子（Sparkle 导出格式），放 GitHub 仓库 `Actions secrets and variables → Actions → Repository secrets`；公钥自动进构建。仓库公开只暴露公钥，私钥只存 Actions secret，两者不冲突 |
| `WINDOWS_CERTIFICATE`、`WINDOWS_CERTIFICATE_PASSWORD` 或 `SIGNPATH_*` | 否 | Authenticode；不配则不签 |

**通道 = GitHub Releases，没有独立部署这一步**：`channelBase` 为 `https://github.com/chencn/LDoDNS/releases/latest/download`，`publish.mjs` 把 `appcast-windows.xml`、安装包与 `SHA256SUMS` 作为资产挂在同一个 release 上（tag `v<version>`），发布该 release 即上线。不建 Pages、不买域名、不加部署 job；`sign-updates.mjs` 里的 `channelBase` 同步改为该地址，保证 appcast 内链接与拉取地址同源。`GH_REPO` 由 workflow 传 `${{ github.repository }}`。发布前核对 Release 不是 draft、没勾 prerelease，否则 `latest` 不会指向它。

### 7.4 发布步骤

改 `VERSION` → PR 合入 `main` → 自动打标签、跑 Windows x64 构建、汇总为一个 draft Release（附 `appcast-windows.xml`、安装包、`SHA256SUMS`）→ 人工核对产物、校验和与安装实测 → 点发布（即上线，`releases/latest/download` 立刻指向新版本）→ 发布后安装该版本，用下一次发版验证一次应用内更新。

## 8. Windows 兼容性核对

### 8.1 结论先说

只做 Windows x64 后，跨平台风险项全部消失（没有 Sparkle/Gatekeeper、没有 Linux 托盘/glibc/FUSE/pkexec）。**底层渲染 `cpui-render` 0.3.0 已有 Windows 实机验证；`cpui` 0.4.3 的 App/Ui/控件层与 cpui-desktop 是首次在 Windows 发布使用**（cpui README 只标注 Windows 10 verified，未写 1809），列为剩余风险：M0 先做最小窗口尖刺，M2/M4 在 Win10 1809 与 Win11 真机覆盖中文输入、托盘、多屏 DPI、自绘标题栏响应式缩放与主题切换。核心风险集中在**管理员安装与升级替换（含失败手动安装）**、**多用户共享数据与全机单实例**、**无 Authenticode 的首次运行提示**、**托盘/最小化交互边界**四处，均有明确处理。

### 8.2 分项

| # | 风险 | 影响 | 处理 |
| --- | --- | --- | --- |
| 1 | **最低 Windows 10 1809 x64** | 更老的系统不支持 | 安装器声明最低版本；CI 用 `windows-2022` 构建，发布前在 Win10 1809 与 Win11 各跑一次 |
| 2 | **无 GPU/OpenGL 依赖**：cpui-render 用 CPU 软件合成 | 相比需要 GPU/OpenGL 的方案更兼容远程桌面/虚拟机/集显 | 无处理，作为收益记录 |
| 3 | **托盘不可用**（`Tray::new` 返回 `Unavailable`；仅无交互式桌面等异常环境） | 无托盘图标 | `close_requested` 直接退出，− 仍走系统最小化（4.2） |
| 4 | **最小化进任务栏**：−、Win+↓、任务栏右键最小化都是系统最小化，停在任务栏 | 与常见桌面窗口习惯不同，是用户定稿的行为 | 标题栏 − 调 `ui.minimize_window()`；只有 ×/Alt+F4/任务栏关闭进托盘；不监听最小化事件、不加轮询 |
| 5 | **自绘标题栏没有 Win11 贴靠布局** | 当前标题栏只有 − 和 ×，没有最大化按钮，无悬停贴靠入口；窗口本身仍可拖大 | 设计如此；窗口用响应式布局支持任意拖大（4.1）；cpui 0.4.3 的 `Element::maximize_button()` 原生支持 `HTMAXBUTTON`，以后加最大化按钮即可恢复贴靠布局 |
| 6 | **管理员模型代价**：`requireAdministrator` 使每次手动启动 GUI（以及从普通终端跑任意 CLI 子命令）触发一次 UAC；标准用户需要输入管理员凭据才能启动，程序运行在管理员上下文；GUI 以管理员运行扩大攻击面 | 日常托盘常驻后基本不触发；登录自启任务不弹 UAC；多用户下配置/证书数据对普通用户不可读（`update/` 安装包只读除外） | 用户已确认方案 A：每机器管理员安装 + exe 清单提权，消除所有中途 UAC 与权限错配；安装器创建 `%ProgramData%\LDoDNS` 并收窄 ACL；安装器、升级脚本、计划任务都以管理员运行 |
| 7 | **安装包覆盖不了正在运行的 `ldodns.exe`**（含提权 daemon） | 静默升级或手动覆盖安装失败、留下混合版本 | 应用内升级：`helper_stop` 立即停服 → GUI 退出 → `update.ps1` 等进程消失（≤30s）→ 静默安装 → 校验哈希 → 重启；手动安装器：先 `helper-stop` 再结束同目录 GUI 进程，失败则中止并提示（6.2） |
| 8 | **无 Authenticode 证书**（不配 `WINDOWS_CERTIFICATE`/`SIGNPATH_*`） | 首次运行 SmartScreen「未知发布者」、UAC 黄色警告 | **用户已确认接受不签**；安装包走 GitHub HTTPS + 应用内 Ed25519 验签，完整性不靠 Authenticode |
| 9 | **仓库必须公开**：更新走 `releases/latest/download`，私有仓库资产匿名下载 404 | 私有仓库 = 应用内更新全部失效 | 仓库设为 public；Actions 分钟数免费 |
| 10 | **GitHub 连通性**：`github.com` 与 `objects.githubusercontent.com`（302 后）在部分网络不稳 | 更新检查或下载失败 | 检查失败不提示、下次周期重试；下载失败提示后用户可手动到 Releases 页取安装包。应用本身不依赖 GitHub（DoH 走独立上游） |
| 11 | **cpui 0.4.3 文档与实机首次使用**：官网教程停在 0.2.1，docs.rs 可能晚于代码；`cpui` 控件层/cpui-desktop 尚无公开的 Windows 发布案例 | 照教程写会编不过或行为不对；新组件可能有个别平台缺陷 | 依赖锁 `=0.4.3`；以本机 registry 源码为准；M0 最小窗口尖刺 + M2/M4 真机验证（8.1） |
| 12 | **更新签名私钥丢失**：appcast 与安装包的信任根是 `LDODNS_UPDATE_PRIVATE_KEY` | 已安装的版本永远无法自动更新到新包（需手动装） | 私钥只放 GitHub 仓库 `Actions secrets and variables → Actions → Repository secrets` 并离线备份；公钥随构建嵌入，不换钥 |
| 13 | **多显示器/DPI**：`ui-window.json` 恢复的坐标可能落在已拔掉的副屏 | 窗口不可见 | 恢复时 clamp 到当前可见工作区（4.1） |
| 14 | **ARM64 Windows 未发原生包** | ARM 机器走 x64 模拟运行 | x64 程序在 Win11 ARM 上可运行；本项目只提供 x64 构建 |
| 15 | **升级后加速状态恢复** | 升级会停掉正在运行的 daemon | 升级前记录 `was_running`，重启带 `--autostart` 自动恢复「加速中」；原来停止则保持停止（6.2） |
| 16 | **系统关机/注销/强杀** | 系统直接结束进程时 daemon 来不及恢复 hosts，下次开机会残留 hosts 项 | 属系统级已知限制；正常退出/升级路径有恢复；文案不说“任何退出方式都会自动恢复” |
| 17 | **配置升级被误重置**（评审发现） | 若按程序版本标记判断配置兼容性，用户配置会在每次升级时被清空 | 配置版本标记使用独立 `CONFIG_SCHEMA_VERSION`，与 `VERSION` 解耦（5.1），升级不重写配置 |
| 18 | **多用户共享同一台机器** | 多个 Windows 用户会抢同一份 hosts、80/443 端口、CA 与计划任务；`cpui-desktop::SingleInstance` 只按用户隔离，不能跨用户防双开 | 数据统一在 `%ProgramData%\LDoDNS` 并收窄 ACL；GUI 路径在同用户 `SingleInstance` 之后再加 `instance.lock` 全机文件锁，另一用户启动时提示「已在本机其他用户下运行」并退出；CLI 直接读写共享状态、跨用户可操作同一个 daemon；计划任务为机器级单名，由最近开启自启的管理员账户拥有 |
| 19 | **升级静默安装失败** | GUI 已退出，若不提示用户会以为升级完成但实际仍是当前版本进程/无进程 | 安装包已完整下载并保存在 `%ProgramData%\LDoDNS\update`；`update.ps1` 失败写日志并弹 MessageBox 给出安装包路径，用户可手动双击安装；不自动回退拉起当前版本 |
| 20 | **卸载清理不彻底/误删** | 残留 CA/计划任务/hosts 或残留数据；或升级时误跑卸载清掉数据 | 卸载器（管理员）统一清理 hosts、计划任务、根证书、`%ProgramData%\LDoDNS`、安装目录、快捷方式、标记与注册表；升级覆盖安装只走安装流程，不调用卸载清理（6.2） |

## 9. 关键设计取舍

| # | 设计 | 理由 |
| --- | --- | --- |
| 1 | 第一版只做 Windows，不包含 macOS/Linux/Android 代码与发布 | 降低第一版复杂度，聚焦 Windows x64 |
| 2 | 配置/数据目录统一 `%ProgramData%\LDoDNS`（全机共享）；文件与标识统一 ldodns 系 | 多用户共享同一份配置/证书/daemon |
| 3 | 托盘与同用户单实例用 cpui-desktop（`Tray` + `SingleInstance`），跨用户加文件锁全机单实例，不提供 tray-shell 子进程及相关子命令 | cpui 官方伴随 crate 覆盖同用户托盘/激活；共享 daemon 必须全机互斥 |
| 4 | 只发管理员每机器安装版（NSIS EXE，`Program Files`），不发便携版；卸载清理数据、证书、计划任务 | 安装态才能走应用内升级；管理员安装消除运行中提权成本；卸载不残留信任根和后台任务 |
| 5 | 关闭（×/Alt+F4/任务栏关闭）进托盘，最小化（−）进任务栏不进托盘；只有托盘「退出程序」真退出 | 用户定稿；− 保留任务栏入口，× 隐藏到托盘继续加速 |
| 6 | 应用内升级：用户确认下载并重启更新，管理员 GUI 先 `helper_stop` 停服恢复 hosts，再由 update.ps1 静默覆盖安装；不依赖租约等待；升级后按升级前状态恢复加速；静默安装失败时弹窗给出已下载安装包路径，用户手动安装 | 用户定稿；管理员权限下无需 UAC，停服可靠，状态连续；失败也不丢安装包 |
| 7 | 界面默认浅色、可切换深色/浅色；提供「检查更新」与启动器更新提示 | 用户定稿；cpui 运行时 `set_appearance` 支持 |
| 8 | 界面用 cpui 组件重新设计，操作路径、文案、确认步骤完整覆盖；**响应式布局，所有页面允许拖大** | 用户定稿；原生 cpui 自绘 |
| 9 | 更新通道走 GitHub Releases 直链，只保留 stable 一条；只发 x64 NSIS EXE（不发 MSI、arm64、x86） | 自用不发独立站点；GitHub `latest` 不收预发布；用户定稿 |
| 10 | 多用户共享：数据统一 `%ProgramData%\LDoDNS`，全机只允许一个 GUI/daemon；标准用户启动需 UAC 输入管理员凭据 | 用户定稿；避免多用户抢端口/hosts，同时用 ACL 保护 CA 私钥 |

## 10. 测试与验收

**单元测试**

- `ldodns-core`：`AppConfig` 默认值/加载、`theme` 默认浅色与切换读写；**配置 schema 标记与程序版本解耦（程序版本变化不重置配置；缺标记但可解析时补标记不覆盖）**；默认路径解析为 `%ProgramData%\LDoDNS` 与 `--config` 覆盖规则；`render_managed_hosts` 与冲突剥离、基线备份恢复（Windows 路径）、属性快照；`domains_hash` 变更触发重建；`state` 读写、租约过期判定（缺失满 8 秒）、死 PID 校正。
- `ldodns-proxy`：`parse_https_answer(_wire)`、`encode_https_answer_svc_params`、`parse_ech_config_param`/`parse_ech_public_name`、`parse_dns_host_override`、`should_skip_request_header`/`should_skip_response_header`、`min_ttl_duration`。
- `ldodns-update`：版本比较、`newest`、签名块验签（正确/篡改/缺块）、`ldodns-installation` 标记判定、安装包 SHA-256 与哈希变化校验。
- `ldodns-app`：clap 命令表；**单实例/全机锁只作用于 GUI 路径（GUI 已运行时 CLI 子命令照常输出）**；cpui `Offscreen` + `Context` 逐帧驱动：点击「开始加速」→ busy → 注入结果 → 状态刷新与 toast；非法边缘节点 `field.error`；确认对话框取消不触发动作；主题切换调用 `set_appearance` 并写回配置；`App::update` 状态机（首帧只开一次窗；关窗后不重开；`pending_quit` 触发退出）。
- `ldodns-platform`：纯函数（`prepare_windows_cli_stdio` 参数判定、`windows_command_line`、`parse_security_sha256_hashes` 等）；窗口位置 clamp；全机 `instance.lock` 文件锁互斥（第二个句柄获取失败、进程退出后可重新获取）。

**真机验收清单**

- Windows 11 x64 与 Windows 10 1809 x64（管理员账号 + 标准用户测试 UAC 行为）：先做 cpui 0.4.3 首轮冒烟（中文输入、自绘标题栏拖动/缩放、**两个页面拖大后的响应式布局**、托盘、浅/深主题切换）；NSIS 安装包（`RequestExecutionLevel admin`）UAC 一次装到 `Program Files`，写 `ldodns-installation`，创建 `%ProgramData%\LDoDNS` 且标准用户读不到 `certs/` 私钥、`update/` 可读；手动启动 GUI 出现 UAC 后无控制台闪现、托盘可见；计划任务登录自启不弹 UAC；**开始加速/停止加速全程无 UAC** → 证书进 Root、hosts 块出现、80/443 监听、`linux.do` ECH 可用、状态卡显示 PID；**× 关闭、Alt+F4、任务栏「关闭窗口」都进托盘，窗口从任务栏消失且加速不断；− 最小化进任务栏（不进托盘，任务栏可见可点回）；托盘左键或菜单「打开主窗口」恢复窗口；只有托盘「退出程序」退出**，退出后 daemon 约 8–10 秒内自停并恢复 hosts；恢复 hosts / 彻底恢复 / 卸载证书；自启计划任务创建/删除并注销重登验证；**应用内升级：点击更新提示→下载验签到 `%ProgramData%\LDoDNS\update`→重启更新→无额外 UAC→GUI 退出、`helper_stop` 已恢复 hosts、进程消失、静默安装成功、重启为新版本；升级前加速中则升级后自动恢复加速，升级前停止则保持停止**；**升级失败路径**（模拟静默安装返回非 0 或主程序哈希未变）：出现 MessageBox 给出安装包路径、安装包仍在 `update/`、日志落盘，手动双击安装包可成功完成升级；**多用户**：用户 A 启动后用户 B 再启动得到「已在本机其他用户下运行」提示并退出，B 能通过 CLI `status` 看到共享状态；计划任务注销重登按归属账户触发；手动双击安装器在应用托盘运行/加速中时自动停服并完成覆盖安装；**卸载**：卸载器 UAC 一次，恢复 hosts、删除计划任务/根证书/`%ProgramData%\LDoDNS`/安装目录/快捷方式/标记与注册表，卸载后重装为全新状态。
- 通用：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --workspace --no-deps`、`cargo test --workspace --locked --no-fail-fast` 全绿；`SHA256SUMS` 覆盖全部资产；`appcast-windows.xml` 验签通过且只列对应安装包。

## 11. 里程碑

| 阶段 | 内容 | 完成标准 |
| --- | --- | --- |
| M0 脚手架与尖刺 | workspace、Cargo、VERSION、toolchain/lints、profiles、CI；cpui 0.4.3 最小窗口尖刺（Win10 1809/Win11：无边框、自绘标题栏、响应式缩放、托盘、主题切换） | `cargo check --workspace` 通过，CI 全绿；尖刺在两类系统跑通 |
| M1 核心业务 | `ldodns-core`（含 schema 标记与 `theme` 字段、默认 `%ProgramData%\LDoDNS` 路径）、`ldodns-proxy`、`ldodns-platform`（Windows 段，windows-sys 0.61，含 `instance.lock` 全机锁）、`ldodns-service`（含 UI lease watchdog）；`ldodns-app` 先只有 clap CLI | Windows 上 `setup/start/stop/status/cleanup` 可用，单测通过；程序版本变化不重置配置；共享路径与全局锁测试通过 |
| M2 cpui 主界面 | `LdodnsApp`、启动器页、响应式布局、状态卡、确认、动作线程、日志与状态轮询、按持有租约启动心跳线程、主题切换 | 仅用 GUI 完成开始→加速→停止→恢复；拖大窗口布局正常；隐藏/最小化后 daemon 不停；浅/深切换生效 |
| M3 详情与设置 | 详情页全部卡片、边缘节点、IPv6、自启、主题、工具信息/检查更新入口 | 信息项与禁用规则完整 |
| M4 托盘、窗口与单实例 | 自绘标题栏、4.2 的关闭/最小化/退出策略（`pending_hide`、`pending_quit` 状态机）、同用户 `SingleInstance` + 全机 `instance.lock`（含 `Err`/抢占失败提示）、cpui-desktop `Tray`、响应式窗口与位置 clamp、requireAdministrator 清单 | 验收清单中的窗口、托盘、权限、多用户单实例项通过 |
| M5 更新与发版 | `ldodns-update`（检查/下载/验签/安装流程、`ldodns-installation` 标记、update.ps1、恢复加速状态、失败弹窗+保留安装包）、每机器 NSIS 管理员安装器（建 ProgramData 与 ACL）、卸载清理（hosts/任务/CA/ProgramData）、`release/`（common + windows）、`xtask`、release workflow | GitHub 上首个正式 release `v1.0.0` 发布成功，`releases/latest/download/appcast-windows.xml` 可匿名取到；用下一个版本在 Windows 完成一次无额外 UAC 的应用内更新且加速状态正确恢复；失败路径弹窗后可手动安装；卸载清理完整 |

## 12. 已定口径

1. **第一版仅 Windows x64**：只做 Windows，macOS/Linux/Android 的代码与发布都不要；最低 Windows 10 1809 x64。
2. **安装与权限**：管理员权限每机器安装（NSIS EXE，`Program Files`）；`ldodns.exe` 清单 `requireAdministrator`；安装时一次 UAC，手工启动一次 UAC（自启任务不弹），运行中开始/停止/升级无 UAC。
3. **窗口行为**：× 关闭、Alt+F4、任务栏关闭都进托盘；− 最小化进任务栏，不进托盘；只有托盘「退出程序」真正退出。界面响应式，允许拖大，按 cpui 组件重新设计。
4. **数据与多用户**：全部数据统一 `%ProgramData%\LDoDNS` 共享；安装器收窄 ACL 保护私钥、`update/` 对普通用户只读；同用户单实例 + 全机 `instance.lock` 单实例；标准用户启动需 UAC 管理员凭据。
5. **主题**：默认浅色，可切换深色/浅色，持久化到 `ldodns.toml`。
6. **升级**：检查发现新版本 → 用户确认后下载验签（保存到 `%ProgramData%\LDoDNS\update`）→ 用户确认「重启并更新」→ 记录加速状态 → `helper_stop` 停服恢复 hosts → update.ps1 等待进程退出 → 静默安装 → 校验哈希 → 重启新版本；加速状态按升级前状态恢复（之前加速则自动恢复，之前停止则保持停止）。静默安装失败弹 MessageBox 给出安装包路径，保留安装包让用户手动安装。不做“下次启动静默更新”，升级不依赖租约过期。
7. **卸载**：卸载器管理员权限，恢复 hosts、删除计划任务、卸载 `LDoDNS Root CA`、删除 `%ProgramData%\LDoDNS` 全部数据、安装目录、快捷方式、安装标记与注册表项；升级覆盖安装不走卸载清理。
8. **界面取舍**：标题栏自绘（`decorations(false)`），只放 − 和 ×，不放最大化按钮，因此没有 Win11 贴靠布局；窗口可拖大且响应式；cpui 0.4.3 的 `.maximize_button()` 原生支持，以后需要可加。
9. **签名**：不配 Authenticode 证书，接受首次运行 SmartScreen「未知发布者」提示（用户已确认）。
10. **其余**：版本从 `1.0.0` 起；更新通道用 `github.com/chencn/LDoDNS` 的 GitHub Releases（仅 stable、公开仓库）；不设开源协议、`publish = false`。
11. **工程约定**：`rust-toolchain.toml` 锁 1.99.1、`edition = "2024"`、`resolver = "3"`、workspace lints、模块 `foo.rs + foo/`、`tests.rs`、CI 四项检查、`dev` 开发 / `main` 发布、`release/common` + `release/windows` + `xtask` 的发布与升级脚本结构（3.1、3.3、3.4、6.1）。