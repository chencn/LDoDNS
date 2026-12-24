# LDoDNS

LDoDNS 是面向 Windows 的 Linux.do 安全 DNS 加速器：通过 DoH 获取 HTTPS RR/ECH 记录并转发到上游，同时管理本地根证书与 hosts 条目。

## 原生 Rust UI，没有 WebView

LDoDNS 的桌面界面是**纯 Rust 原生 UI**：

- 使用 [cpui](https://github.com/DEEIX-AI/cpui) + `cpui-desktop` 构建
- **不使用 WebView / WebView2、Electron、Tauri、Chromium、Node.js 或任何前端构建链路**
- 不内嵌浏览器内核，也不依赖系统 WebView 运行时；界面布局、控件、主题、绘制全部由 Rust 代码完成
- [cpui](https://cpui.io) 是 CPU 软件渲染的立即模式 UI 框架，体积小、内存占用低、启动快；`cpui-desktop` 负责系统托盘与单实例

## 功能

- 一键开始/停止加速；启动后默认自动开启加速，开机自启时静默进入托盘
- 托盘常驻：关闭窗口进入托盘且加速不中断，标题栏横杠最小化到任务栏，只有托盘“退出程序”才真正退出
- 单实例：重复启动会唤起已有窗口；同一台电脑多个 Windows 用户共享一份配置、状态与 daemon
- 安全 DNS 代理：支持 DoH（HTTPS/SVCB）、HTTPS RR 解析、ECH、解析缓存与 TTL、边缘节点覆盖
- 本地根证书自动生成、安装与卸载；hosts 写入、备份、恢复与清理
- 开机自启动（计划任务，登录时无 UAC）
- 应用内更新：GitHub Releases appcast + Ed25519 验签 + SHA-256 校验，下载完成后由用户确认重启安装
- 完整 CLI：`init-config`、`setup`、`run`、`start`、`stop`、`status`、`clean-hosts`、`apply-hosts`、`backup-hosts`、`restore-hosts`、`uninstall-cert`、`cleanup`、`enable-autostart`、`disable-autostart` 等

## 平台与安装

- 仅支持 **Windows x64**，最低 **Windows 10 1809**（Windows 11 x64 同样支持）
- 仅提供管理员权限的每机器安装包（NSIS EXE）：默认安装到 `%ProgramFiles%\LDoDNS`
- `ldodns.exe` 清单声明 `requireAdministrator`，手动启动会弹一次 UAC；安装后开始/停止加速、证书、hosts 与升级全程不再中途提权
- 数据统一存放在 `%ProgramData%\LDoDNS`（配置 `ldodns.toml`、证书 `certs/`、运行时文件 `runtime/`、更新包 `update/`），卸载时一并清理
- 不提供便携版、MSI、ARM64 或 x86 版本

## 从源码构建

要求：Rust 工具链按 `rust-toolchain.toml`（`1.99.1`）安装；打安装包时另需 NSIS。

```powershell
# 构建可执行文件
cargo build --release -p ldodns

# 本地检查
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
$env:LDODNS_DEV_NO_ADMIN = "1"
cargo test --workspace --locked --no-fail-fast
```

`LDODNS_DEV_NO_ADMIN=1` 仅用于本地开发/测试时省略可执行文件的管理员清单，不要用于发布构建。

## CLI 示例

```powershell
ldodns status
ldodns start
ldodns stop
ldodns restore-hosts
ldodns cleanup
ldodns --config D:\path\ldodns.toml status
```

## 工程结构

| crate | 职责 |
| --- | --- |
| `ldodns` | 可执行入口 `main.rs` 与 Windows 资源/清单 `build.rs` |
| `ldodns-app` | cpui GUI、页面、自绘标题栏、主题、托盘、单实例、CLI 与更新 UI |
| `ldodns-service` | 安装/启动/停止/状态/清理、daemon、UI 租约与 helper |
| `ldodns-proxy` | DoH、HTTPS RR/ECH、TLS 终止与上游转发 |
| `ldodns-core` | 配置、路径、状态、日志、hosts 与证书 |
| `ldodns-platform` | Windows 系统适配：提权、进程、证书、自启、全机锁等 |
| `ldodns-update` | appcast、Ed25519 验签、下载与 Windows 安装投递 |
| `ldodns-version` | 从根目录 `VERSION` 嵌入版本号 |
| `xtask` | 图标与 Windows appcast 生成工具 |

更详细的设计与行为约束见 [`docs/implementation-plan.md`](docs/implementation-plan.md)。

## 发布与更新

- 版本号唯一来源是根目录 `VERSION`
- 推送到 `main` 后由 GitHub Actions 的 `Release Tag` 创建 `v<version>` 标签，`Release` 构建 Windows x64 NSIS 安装包并生成签名的 `appcast-windows.xml` 草稿资产
- 更新通道为 `https://github.com/chencn/LDoDNS/releases/latest/download`
- 人工核对并发布 draft Release 后，最新版更新地址生效

## 参考资料

- [cpui](https://github.com/DEEIX-AI/cpui) / [cpui.io](https://cpui.io)：Rust CPU 渲染原生 UI 框架；本项目按发布源码实现（官网教程可能滞后）
- [Linux.do-Accelerator](https://github.com/fjh1997/Linux.do-Accelerator)：业务逻辑、代理引擎与 Windows 端功能参考
