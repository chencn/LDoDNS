//! cpui desktop GUI, tray integration and upgrade flow.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use cpui::accesskit::Role;
use cpui::{
    App, AppControl, Appearance, Bitmap, Color, ColorStop, CursorIcon, FillRule, Font, Frame,
    GradientShape, IconName, LineCap, Locale, Options, Path as UiPath, Rect, Sizing, StrokeStyle,
    Theme, Ui, Waker, Window,
};
use cpui_desktop::{Acquired, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use ldodns_core::config::AppConfig;
use ldodns_core::paths::AppPaths;
use ldodns_core::runtime_log;
use ldodns_core::state::{self, ServiceState};
use ldodns_plugin::{self, InstalledPlugin};
use ldodns_service as service;
use ldodns_update::{Downloaded, Item};
use ldodns_version::VERSION;

const APP_ID: &str = "io.linuxdo.ldodns";
const ICON_BYTES: &[u8] = include_bytes!("../../../assets/icons/ldodns-64.png");
const TAG_BACKDROP: u32 = 0;
/// 标题栏提示停留 30 秒后自动消失。
const TITLE_NOTICE_DURATION: Duration = Duration::from_secs(15);
/// 普通提示停留 4 秒后自动消失。
const TOAST_DURATION: Duration = Duration::from_secs(4);

#[derive(Debug)]
enum Event {
    ActionDone {
        action: &'static str,
        result: Result<(), String>,
    },
    Status(ServiceState),
    Logs(Vec<String>),
    UpdateChecked(Result<Option<Item>, String>),
    UpdateProgress(u8),
    UpdateDownloaded {
        item: Item,
        result: Result<Downloaded, String>,
    },
    UpdateLaunch {
        downloaded: Downloaded,
        result: Result<(), String>,
    },
    AutostartDone {
        enabled: bool,
        result: Result<(), String>,
    },
}

enum UpdateUi {
    Idle,
    Checking,
    Available(Item),
    Downloading {
        item: Item,
        percent: u8,
    },
    Ready(Downloaded),
    DownloadFailed {
        item: Item,
        error: String,
    },
    InstallFailed {
        downloaded: Downloaded,
        error: String,
    },
    CheckFailed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Launcher,
    Details,
    Plugins,
    Settings,
}

/// 首页大按钮的展示状态，区分启动、停止、运行与其他后台动作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionPhase {
    Idle,
    Starting,
    Stopping,
    Running,
    Working,
}

fn action_phase(running: bool, busy: Option<&'static str>) -> ActionPhase {
    match busy {
        Some("start") => ActionPhase::Starting,
        Some("stop") => ActionPhase::Stopping,
        Some(_) => ActionPhase::Working,
        None if running => ActionPhase::Running,
        None => ActionPhase::Idle,
    }
}

struct LdodnsApp {
    paths: AppPaths,
    config_path: PathBuf,
    config: AppConfig,
    page: Page,
    status: ServiceState,
    logs: Vec<String>,
    busy: Option<&'static str>,
    /// 开机自启动计划任务正在后台创建或删除。
    autostart_busy: bool,
    lease_active: Arc<AtomicBool>,
    sender: Sender<Event>,
    receiver: Receiver<Event>,
    waker: Option<Waker>,
    started: bool,
    pending_hide: bool,
    quitting: bool,
    allow_close: bool,
    _machine_lock: Option<ldodns_platform::InstanceLock>,
    _instance: SingleInstance,
    tray: Option<Tray>,
    update: UpdateUi,
    app_icon: Option<Bitmap>,
    auto_start_pending: bool,
    /// 由开机自启/更新后恢复启动：窗口直接在托盘启动；用户点击托盘或二次启动激活时取消。
    start_in_tray: bool,
    toast: Option<(String, Instant)>,
    /// 首页标题栏中央的临时文字提示及其出现时间。
    title_notice: Option<(String, Instant)>,
    /// 网络设置草稿：输入阶段不落盘，点击保存或切换开关时统一提交。
    edge_draft: String,
    /// 已安装插件清单；只读 manifest，不加载 DLL。
    plugins: Vec<InstalledPlugin>,
}

impl LdodnsApp {
    fn show_toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    /// 统一拦截重复动作：已有动作未完成时静默忽略，避免连点重复拉起线程。
    fn begin_action(&mut self, action: &'static str) -> bool {
        if self.busy.is_some() {
            return false;
        }
        self.title_notice = None;
        self.busy = Some(action);
        if action == "start" {
            self.lease_active.store(true, Ordering::SeqCst);
        }
        self.send_action(action);
        true
    }

    fn quit_application(&mut self, app: &mut AppControl<'_>) {
        self.lease_active.store(false, Ordering::SeqCst);
        let _ = state::clear_ui_lease(&self.paths);
        app.quit();
    }

    fn send_action(&self, action: &'static str) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let config_path = self.config_path.clone();
        let paths = self.paths.clone();
        thread::spawn(move || {
            // 守护进程在启动时立刻检查 UI 租约；必须在拉起 daemon 前写入租约，否则看门狗不会接管。
            if action == "start" {
                let _ = state::touch_ui_lease(&paths, std::process::id());
            }
            let result = match action {
                "start" => service::helper_start(Some(config_path)).map_err(|e| format!("{e:#}")),
                "stop" => service::helper_stop(Some(config_path)).map_err(|e| format!("{e:#}")),
                "clean_hosts" => {
                    service::clean_hosts(Some(config_path)).map_err(|e| format!("{e:#}"))
                }
                "restore_hosts" => {
                    service::restore_hosts(Some(config_path)).map_err(|e| format!("{e:#}"))
                }
                "uninstall_cert" => {
                    service::uninstall_certificate(Some(config_path)).map_err(|e| format!("{e:#}"))
                }
                "cleanup" => service::cleanup(Some(config_path)).map_err(|e| format!("{e:#}")),
                _ => Ok(()),
            };
            if result.is_ok() && (action == "stop" || action == "cleanup") {
                let _ = state::clear_ui_lease(&paths);
            }
            let _ = sender.send(Event::ActionDone { action, result });
            waker.wake();
        });
    }

    fn trigger_check_update(&mut self) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let accelerate = self.config.update_accelerate;
        self.update = UpdateUi::Checking;
        thread::spawn(move || {
            let result = ldodns_update::check_latest(accelerate).map_err(|e| format!("{e:#}"));
            let _ = sender.send(Event::UpdateChecked(result));
            waker.wake();
        });
    }

    fn start_download(&mut self, item: Item) {
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let dir = self.paths.update_dir.clone();
        let accelerate = self.config.update_accelerate;
        self.update = UpdateUi::Downloading {
            item: item.clone(),
            percent: 0,
        };
        thread::spawn(move || {
            let progress_sender = sender.clone();
            let progress_waker = waker.clone();
            let result =
                ldodns_update::download_with_progress(&item, &dir, accelerate, |percent| {
                    let _ = progress_sender.send(Event::UpdateProgress(percent));
                    progress_waker.wake();
                })
                .map_err(|e| format!("{e:#}"));
            let _ = sender.send(Event::UpdateDownloaded { item, result });
            waker.wake();
        });
    }

    fn trigger_download(&mut self) {
        if let UpdateUi::Available(item) = &self.update {
            let item = item.clone();
            self.start_download(item);
        }
    }

    fn trigger_launch_update(&mut self) {
        if self.busy.is_some() {
            return;
        }
        let downloaded = match &self.update {
            UpdateUi::Ready(downloaded) => downloaded.clone(),
            UpdateUi::InstallFailed { downloaded, .. } => downloaded.clone(),
            _ => return,
        };
        if !downloaded.path.exists() {
            self.update = UpdateUi::Idle;
            self.show_toast("安装包已不存在，请重新检查更新");
            return;
        }
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let config_path = self.config_path.clone();
        let paths = self.paths.clone();
        let was_running = self.status.running || self.lease_active.load(Ordering::SeqCst);
        self.lease_active.store(false, Ordering::SeqCst);
        let _ = state::clear_ui_lease(&paths);
        self.busy = Some("update");
        thread::spawn(move || {
            let _ = service::helper_stop(Some(config_path));
            let result = ldodns_update::launch_installer(&downloaded, was_running)
                .map_err(|e| format!("{e:#}"));
            let _ = sender.send(Event::UpdateLaunch { downloaded, result });
            waker.wake();
        });
    }

    fn handle_update_click(&mut self) {
        match &self.update {
            UpdateUi::Available(item) => {
                let item = item.clone();
                self.start_download(item);
            }
            UpdateUi::Ready(_) | UpdateUi::InstallFailed { .. } => self.trigger_launch_update(),
            UpdateUi::DownloadFailed { item, .. } => {
                let item = item.clone();
                self.start_download(item);
            }
            UpdateUi::CheckFailed(_) => self.trigger_check_update(),
            _ => {}
        }
    }

    fn save_config(&mut self, _ui: &mut Ui<'_>) {
        if let Err(err) = save_config(&self.config_path, &self.config) {
            self.show_toast(format!("保存配置失败：{err:#}"));
        }
    }

    /// 开机自启动的注册表/计划任务操作放到后台线程，避免阻塞界面点击反馈。
    fn start_autostart_toggle(&mut self, enabled: bool) -> bool {
        if self.autostart_busy {
            return false;
        }
        let Some(waker) = self.waker.clone() else {
            return false;
        };
        self.autostart_busy = true;
        let sender = self.sender.clone();
        let config_path = self.config_path.clone();
        thread::spawn(move || {
            let result = if enabled {
                ldodns_platform::autostart::enable(&config_path)
            } else {
                ldodns_platform::autostart::disable()
            }
            .map_err(|err| format!("{err:#}"));
            let _ = sender.send(Event::AutostartDone { enabled, result });
            waker.wake();
        });
        true
    }

    fn handle_update_checked(&mut self, result: Result<Option<Item>, String>) {
        match result {
            Ok(Some(item)) => {
                if ldodns_update::version_newer(item.version.trim(), VERSION.trim()) {
                    self.update = UpdateUi::Available(item);
                } else {
                    self.update = UpdateUi::Idle;
                    self.show_toast("当前已是最新版本");
                }
            }
            Ok(None) => {
                self.update = UpdateUi::Idle;
                self.show_toast("当前已是最新版本");
            }
            Err(err) => {
                self.update = UpdateUi::CheckFailed(err);
            }
        }
    }

    fn ui_launcher(&mut self, ui: &mut Ui<'_>) {
        let running = self.status.running;
        let pid = self.status.pid;
        let busy = self.busy;
        let error = self.status.last_error.clone();
        let update = &self.update;
        let update_visible = !matches!(update, UpdateUi::Idle);
        let mut go_details = false;
        let mut go_plugins = false;
        let mut go_settings = false;
        let mut click_action = false;
        let mut click_update = false;

        ui.stack().w_fill().h_fill().children(|ui| {
            // 首页只留中间的大按钮；详情、更新状态和设置都收进右下角。
            ui.column()
                .w_fill()
                .h_fill()
                .items_center()
                .justify_center()
                .gap(8)
                .children(|ui| {
                    if big_action_button(ui, running, busy) {
                        click_action = true;
                    }
                    ui_status_caption(ui, running, pid, busy, error.as_deref());
                });

            ui.row()
                .absolute()
                .right(18)
                .bottom(12)
                .items_center()
                .gap(4)
                .children(|ui| {
                    if update_visible && update_status_button(ui, update, busy.is_some()) {
                        click_update = true;
                    }
                    // 三个入口只画图标，和背景融为一体；不显示文字或按钮底框。
                    if corner_icon_button(ui, IconName::Info, "详情") {
                        go_details = true;
                    }
                    if corner_icon_button(ui, IconName::Plug, "插件") {
                        go_plugins = true;
                    }
                    if corner_icon_button(ui, IconName::Settings, "设置") {
                        go_settings = true;
                    }
                });
        });

        if click_update {
            self.handle_update_click();
        }
        if go_details {
            self.page = Page::Details;
        }
        if go_plugins {
            self.plugins = ldodns_plugin::discover_default();
            self.page = Page::Plugins;
        }
        if go_settings {
            self.page = Page::Settings;
        }
        if click_action && self.busy.is_none() {
            if running {
                // 单击“加速中”直接开始停止加速，进行中状态显示为“停止加速中”。
                if self.begin_action("stop") {
                    ui.request_repaint();
                }
            } else if self.begin_action("start") {
                // 动作状态在本次绘制之后才写入，主动请求下一帧立即显示“正在启动”和动画。
                ui.request_repaint();
            }
        }
    }

    fn has_update_content(&self) -> bool {
        matches!(
            self.update,
            UpdateUi::Available(_)
                | UpdateUi::Downloading { .. }
                | UpdateUi::Ready(_)
                | UpdateUi::DownloadFailed { .. }
                | UpdateUi::InstallFailed { .. }
        )
    }

    fn ui_update_content(&mut self, ui: &mut Ui<'_>) {
        match &self.update {
            UpdateUi::Ready(downloaded) => {
                let version = downloaded.version.clone();
                let mut launch = false;
                ios_row(ui, |ui| {
                    ui.text(format!("新版本 {version} 已就绪")).text_size(15.0);
                    if ui
                        .button("重启并更新")
                        .primary()
                        .small()
                        .disabled(self.busy.is_some())
                        .clicked()
                    {
                        launch = true;
                    }
                });
                if launch {
                    self.trigger_launch_update();
                }
            }
            UpdateUi::Available(item) => {
                let version = item.version.clone();
                let mut download = false;
                ios_row(ui, |ui| {
                    ui.text(format!("发现新版本 {version}")).text_size(15.0);
                    if ui.button("下载更新").primary().small().clicked() {
                        download = true;
                    }
                });
                if download {
                    self.trigger_download();
                }
            }
            UpdateUi::Downloading { item, percent } => {
                let text = format!("正在下载 {}：{percent}%", item.version);
                ios_row(ui, |ui| {
                    ui.text(text).text_size(15.0);
                    ui.button("下载中").outline().small().disabled(true);
                });
            }
            UpdateUi::DownloadFailed { error, .. } => {
                let error = error.clone();
                let theme = ui.theme();
                let mut retry = false;
                ios_row(ui, |ui| {
                    ui.text("下载更新失败").text_size(15.0);
                    if ui.button("重试").primary().small().clicked() {
                        retry = true;
                    }
                });
                ui.column().w_fill().px(16).pb(12).children(|ui| {
                    ui.text(error).text_sm().text_color(theme.danger);
                });
                if retry {
                    self.handle_update_click();
                }
            }
            UpdateUi::InstallFailed { downloaded, error } => {
                let version = downloaded.version.clone();
                let error = error.clone();
                let theme = ui.theme();
                let mut retry = false;
                ios_row(ui, |ui| {
                    ui.text(format!("更新 {version} 安装失败")).text_size(15.0);
                    if ui
                        .button("重试")
                        .primary()
                        .small()
                        .disabled(self.busy.is_some())
                        .clicked()
                    {
                        retry = true;
                    }
                });
                ui.column().w_fill().px(16).pb(12).children(|ui| {
                    ui.text(error).text_sm().text_color(theme.danger);
                });
                if retry {
                    self.trigger_launch_update();
                }
            }
            _ => {}
        }
    }

    fn ui_details(&mut self, ui: &mut Ui<'_>) {
        ui.column()
            .w_fill()
            .h_fill()
            .px(20)
            .pt(2)
            .pb(20)
            .children(|ui| {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().gap(22).pb(20).pr(6).children(|ui| {
                        self.ui_status_card(ui);
                        self.ui_tools_card(ui);
                        self.ui_logs_card(ui);
                    });
                });
            });
    }

    fn ui_settings(&mut self, ui: &mut Ui<'_>) {
        ui.column()
            .w_fill()
            .h_fill()
            .px(20)
            .pt(2)
            .pb(20)
            .children(|ui| {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().gap(22).pb(20).pr(6).children(|ui| {
                        self.ui_network_card(ui);
                        self.ui_system_card(ui);
                        self.ui_update_card(ui);
                    });
                });
            });
    }

    fn ui_plugins(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        let plugin_busy = self.busy.is_some();
        let mut toggle: Option<(String, bool)> = None;

        ui.column()
            .w_fill()
            .h_fill()
            .px(20)
            .pt(2)
            .pb(20)
            .children(|ui| {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().gap(22).pb(20).pr(6).children(|ui| {
                        if self.plugins.is_empty() {
                            ios_section(ui, "插件", |ui| {
                                ui.column().w_fill().px(16).py(12).children(|ui| {
                                    ui.text("未发现插件").text_sm().muted();
                                });
                            });
                        } else {
                            ios_section(ui, "已安装", |ui| {
                                for (index, plugin) in self.plugins.iter().enumerate() {
                                    if index > 0 {
                                        ios_divider(ui);
                                    }
                                    let mut enabled = ldodns_plugin::is_enabled(
                                        &self.config,
                                        &plugin.manifest.id,
                                    );
                                    let mut changed = false;
                                    ios_row_disabled(ui, plugin_busy, |ui| {
                                        ui.column().gap(2).children(|ui| {
                                            ui.row().items_center().gap(6).children(|ui| {
                                                ui.text(&plugin.manifest.name).text_size(15.0);
                                                if plugin.manifest.experimental {
                                                    ui.text("实验性")
                                                        .text_size(11.0)
                                                        .font_bold()
                                                        .text_color(theme.warning);
                                                }
                                            });
                                            if !plugin.manifest.description.is_empty() {
                                                ui.text(&plugin.manifest.description)
                                                    .text_sm()
                                                    .muted();
                                            }
                                            ui.text(format!("版本 {}", plugin.manifest.version))
                                                .text_sm()
                                                .text_color(theme.muted_foreground.alpha(0.8));
                                        });
                                        if ui
                                            .switch(&mut enabled, "")
                                            .aria_label("启用插件")
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                    if changed {
                                        toggle = Some((plugin.manifest.id.clone(), enabled));
                                    }
                                }
                            });
                        }
                    });
                });
            });

        if let Some((plugin_id, enabled)) = toggle {
            self.set_plugin_enabled(&plugin_id, enabled, ui);
        }
    }

    fn set_plugin_enabled(&mut self, plugin_id: &str, enabled: bool, ui: &mut Ui<'_>) {
        if self.busy.is_some() {
            return;
        }
        let Some(plugin) = self
            .plugins
            .iter()
            .find(|plugin| plugin.manifest.id == plugin_id)
            .cloned()
        else {
            self.show_toast("插件未安装或清单无效");
            return;
        };
        if enabled && let Err(error) = ldodns_plugin::probe_profile(&plugin) {
            self.show_toast(format!("插件加载失败：{error:#}"));
            return;
        }

        if enabled {
            self.config.plugins_enabled = true;
            self.config
                .plugins_active
                .insert(plugin_id.to_string(), true);
        } else {
            self.config
                .plugins_active
                .insert(plugin_id.to_string(), false);
            if !self.config.plugins_active.values().any(|active| *active) {
                self.config.plugins_enabled = false;
            }
        }
        self.save_config(ui);

        let was_running = self.status.running || self.lease_active.load(Ordering::SeqCst);
        if !was_running {
            self.show_toast(if enabled {
                format!("已开启 {}", plugin.manifest.name)
            } else {
                format!("已关闭 {}", plugin.manifest.name)
            });
            return;
        }

        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let config_path = self.config_path.clone();
        let paths = self.paths.clone();
        let pid = std::process::id();
        self.busy = Some("plugin");
        self.title_notice = None;
        self.lease_active.store(true, Ordering::SeqCst);
        let _ = state::touch_ui_lease(&paths, pid);
        thread::spawn(move || {
            // 插件会改变 hosts、证书 SAN 与代理策略，运行中切换时重启服务使其立即生效。
            let result = service::helper_stop(Some(config_path.clone()))
                .and_then(|_| {
                    let _ = state::touch_ui_lease(&paths, pid);
                    service::helper_start(Some(config_path))
                })
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(Event::ActionDone {
                action: "plugin",
                result,
            });
            waker.wake();
        });
    }

    fn ui_status_card(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        let running = self.status.running;
        ios_section(ui, "状态", |ui| {
            ios_row(ui, |ui| {
                ui.text("加速状态").text_size(15.0);
                let dot = if running {
                    theme.success
                } else {
                    theme.muted_foreground.alpha(0.5)
                };
                ui.row().items_center().gap(6).children(|ui| {
                    ui.canvas(8.0, 8.0).pointer_events_none().paint(move |p| {
                        let (w, h) = p.size();
                        p.rounded(Rect::new(0.0, 0.0, w, h), w / 2.0, dot);
                    });
                    ui.text(if running { "加速中" } else { "未加速" })
                        .text_size(14.0)
                        .text_color(if running {
                            theme.success
                        } else {
                            theme.muted_foreground
                        });
                });
            });
            if let Some(pid) = self.status.pid {
                ios_divider(ui);
                ios_row(ui, |ui| {
                    ui.text("进程 PID").text_size(15.0);
                    ui.text(pid.to_string())
                        .text_size(14.0)
                        .mono()
                        .text_color(theme.muted_foreground);
                });
            }
            if let Some(err) = &self.status.last_error
                && !err.is_empty()
            {
                ios_divider(ui);
                ui.column().w_fill().px(16).py(12).gap(4).children(|ui| {
                    ui.text("最近错误").text_sm().muted();
                    ui.text(err).text_sm().text_color(theme.danger);
                });
            }
        });
    }

    fn ui_network_card(&mut self, ui: &mut Ui<'_>) {
        let mut edge_commit = false;
        let mut ipv6_changed = false;
        ios_section(ui, "网络", |ui| {
            ios_row(ui, |ui| {
                ui.text("边缘节点").text_size(15.0);
                // 输入组合期间只更新草稿，失焦或回车时落盘。
                let input = ui
                    .text_input(&mut self.edge_draft)
                    .small()
                    .w(300.0)
                    .placeholder("默认节点")
                    .response();
                if input.lost_focus() || input.submitted() {
                    edge_commit = true;
                }
            });
            ios_divider(ui);
            ios_row(ui, |ui| {
                ui.text("托管解析优先 IPv6").text_size(15.0);
                if ui
                    .switch(&mut self.config.managed_prefer_ipv6, "")
                    .aria_label("托管解析优先 IPv6")
                    .changed()
                {
                    ipv6_changed = true;
                }
            });
        });
        if edge_commit {
            let trimmed = self.edge_draft.trim();
            let next = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
            if next != self.config.edge_node {
                self.config.edge_node = next;
                self.save_config(ui);
                self.show_toast("网络设置已保存");
            }
        }
        if ipv6_changed {
            self.save_config(ui);
            self.show_toast("网络设置已保存");
        }
    }

    fn ui_system_card(&mut self, ui: &mut Ui<'_>) {
        let mut autostart = self.config.autostart;
        let autostart_busy = self.autostart_busy;
        let mut autostart_changed = false;
        ios_section(ui, "系统", |ui| {
            ios_row_disabled(ui, autostart_busy, |ui| {
                ui.text("开机自启动").text_size(15.0);
                if ui
                    .switch(&mut autostart, "")
                    .aria_label("开机自启动")
                    .changed()
                {
                    autostart_changed = true;
                }
            });
            ios_divider(ui);
            ios_row(ui, |ui| {
                ui.text("外观").text_size(15.0);
                let mut dark = self.config.theme == "dark";
                let changed =
                    ui.segmented(&mut dark)
                        .small()
                        .aria_label("外观")
                        .children(|group| {
                            group.item(false, "浅色");
                            group.item(true, "深色");
                        });
                if changed {
                    self.config.theme = if dark { "dark" } else { "light" }.to_string();
                    ui.set_appearance(if dark {
                        Appearance::Dark
                    } else {
                        Appearance::Light
                    });
                    self.save_config(ui);
                }
            });
        });
        if autostart_changed && !self.autostart_busy {
            // 先立即更新开关和配置，后台线程再创建/删除计划任务，避免 PowerShell 等子进程阻塞界面。
            self.config.autostart = autostart;
            self.save_config(ui);
            if !self.start_autostart_toggle(autostart) {
                self.config.autostart = !autostart;
                self.show_toast("开机自启动正在处理中，请稍后重试");
            }
            ui.request_repaint();
        }
    }

    fn ui_tools_card(&mut self, ui: &mut Ui<'_>) {
        ios_section(ui, "维护", |ui| {
            if ios_action_row(ui, "恢复 hosts", false) && self.busy.is_none() {
                ui.open_dialog("confirm-restore-hosts");
            }
            ios_divider(ui);
            if ios_action_row(ui, "清理 hosts", false) && self.busy.is_none() {
                ui.open_dialog("confirm-clean-hosts");
            }
            ios_divider(ui);
            if ios_action_row(ui, "卸载根证书", false) && self.busy.is_none() {
                ui.open_dialog("confirm-uninstall-cert");
            }
        });
        ios_section(ui, "危险操作", |ui| {
            if ios_action_row(ui, "清理环境", true) && self.busy.is_none() {
                ui.open_dialog("confirm-cleanup");
            }
        });

        let confirmed = [
            (
                "restore_hosts",
                ui.alert_dialog("confirm-restore-hosts", "恢复 hosts？")
                    .description("将覆盖当前 hosts。")
                    .confirm("恢复")
                    .danger()
                    .confirmed(),
            ),
            (
                "clean_hosts",
                ui.alert_dialog("confirm-clean-hosts", "清理 hosts？")
                    .description("仅移除 LDoDNS 管理的条目。")
                    .confirm("清理")
                    .danger()
                    .confirmed(),
            ),
            (
                "uninstall_cert",
                ui.alert_dialog("confirm-uninstall-cert", "卸载根证书？")
                    .description("浏览器将不再信任本地证书。")
                    .confirm("卸载")
                    .danger()
                    .confirmed(),
            ),
            (
                "cleanup",
                ui.alert_dialog("confirm-cleanup", "彻底恢复？")
                    .description("将停止加速并清理所有运行时数据。")
                    .confirm("彻底恢复")
                    .danger()
                    .confirmed(),
            ),
        ];
        for (action, done) in confirmed {
            if done && self.busy.is_none() {
                self.begin_action(action);
            }
        }
    }

    fn ui_update_card(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        let mut accelerate = self.config.update_accelerate;
        let mut accelerate_changed = false;
        ios_section(ui, "关于", |ui| {
            ios_row(ui, |ui| {
                ui.text("版本").text_size(15.0);
                ui.text(VERSION.trim())
                    .text_size(14.0)
                    .text_color(theme.muted_foreground);
            });
            ios_divider(ui);
            ios_row(ui, |ui| {
                ui.text("更新下载加速").text_size(15.0);
                if ui
                    .switch(&mut accelerate, "")
                    .aria_label("更新下载加速")
                    .changed()
                {
                    accelerate_changed = true;
                }
            });
            ios_divider(ui);
            let checking = matches!(self.update, UpdateUi::Checking);
            if checking {
                ios_row(ui, |ui| {
                    ui.text("检查更新").text_size(15.0);
                    ui.text("检查中…")
                        .text_size(14.0)
                        .text_color(theme.muted_foreground);
                });
            } else if ios_action_row(ui, "检查更新", false) {
                if !ldodns_update::enabled() {
                    self.show_toast("当前构建未启用自动更新通道");
                } else if !ldodns_update::is_installed() {
                    self.show_toast("仅安装版支持自动更新");
                } else {
                    self.trigger_check_update();
                }
            }
            if self.has_update_content() {
                ios_divider(ui);
                self.ui_update_content(ui);
            }
            if let UpdateUi::CheckFailed(err) = &self.update {
                ios_divider(ui);
                ui.column().w_fill().px(16).py(12).children(|ui| {
                    ui.text(err).text_sm().text_color(theme.danger);
                });
            }
        });
        if accelerate_changed {
            self.config.update_accelerate = accelerate;
            self.save_config(ui);
            self.show_toast(if accelerate {
                "已开启更新下载加速"
            } else {
                "已关闭更新下载加速"
            });
        }
    }

    fn ui_toast(&self, ui: &mut Ui<'_>) {
        let Some((text, _)) = &self.toast else {
            return;
        };
        let theme = ui.theme();
        let surface = if theme.is_dark() {
            Color::hex(0x242B3B).alpha(0.94)
        } else {
            Color::hex(0xFFFFFF).alpha(0.94)
        };
        ui.row()
            .absolute()
            .right(16)
            .top(48)
            .max_w(280)
            .items_center()
            .px(12)
            .py(8)
            .rounded(14)
            .bg(surface)
            .border(1.0, glass_border(&theme))
            .shadow(18, 5, glass_shadow(&theme))
            .children(|ui| {
                ui.text(text).text_size(13.0).text_color(theme.foreground);
            });
    }

    fn ui_logs_card(&mut self, ui: &mut Ui<'_>) {
        ios_section(ui, "日志", |ui| {
            ui.column().w_fill().px(16).py(12).gap(4).children(|ui| {
                if self.logs.is_empty() {
                    ui.text("暂无日志").text_sm().muted();
                } else {
                    for line in self.logs.iter().rev().take(40) {
                        ui.text(line).text_sm().mono().muted();
                    }
                }
            });
        });
    }
}

impl App for LdodnsApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let dark = self.config.theme == "dark";
        ui.set_appearance(if dark {
            Appearance::Dark
        } else {
            Appearance::Light
        });
        if !self.started || ui.window() != Window::MAIN {
            return;
        }
        // close_requested 返回 false 后 runner 不会调用 update，只在下一帧重绘，因此隐藏动作放在 ui 帧内。
        if self.pending_hide {
            self.pending_hide = false;
            ui.hide_window();
            return;
        }
        if let Some((_, shown_at)) = &self.toast {
            let elapsed = shown_at.elapsed();
            if elapsed >= TOAST_DURATION {
                self.toast = None;
            } else {
                ui.request_repaint_after(TOAST_DURATION - elapsed);
            }
        }
        if let Some((_, shown_at)) = &self.title_notice {
            let elapsed = shown_at.elapsed();
            if elapsed >= TITLE_NOTICE_DURATION {
                self.title_notice = None;
            } else {
                ui.request_repaint_after(TITLE_NOTICE_DURATION - elapsed);
            }
        }
        let title_notice = self.title_notice.as_ref().map(|(text, _)| text.clone());

        ui.stack().fill().children(|ui| {
            ui.custom_area(TAG_BACKDROP, Sizing::FILL, Sizing::FILL)
                .pointer_events_none();
            ui.column().fill().children(|ui| {
                // 自绘标题栏：横杠最小化到任务栏，叉号与 Alt+F4 走同一关闭路径进入托盘。
                // 子页面把 logo 位让给液态玻璃返回按钮，标题在标题栏正中，左右等宽保证真正居中。
                let mut back_requested = false;
                ui.row()
                    .w_fill()
                    .items_center()
                    .px(20)
                    .pt(10)
                    .pb(6)
                    .drag_window()
                    .children(|ui| {
                        if self.page == Page::Launcher {
                            ui.row().w_fill().items_center().children(|ui| {
                                ui.row().w(88.0).gap(8).items_center().children(|ui| {
                                    if let Some(icon) = &self.app_icon {
                                        ui.image(icon).size(18.0, 18.0);
                                    }
                                    ui.text("LDoDNS").font_bold().text_size(15);
                                });
                                ui.row().w_fill().justify_center().children(|ui| {
                                    if let Some(notice) = &title_notice {
                                        let color = ui.theme().foreground.alpha(0.78);
                                        ui.text(notice).font_bold().text_size(13).text_color(color);
                                    }
                                });
                                ui.row()
                                    .w(88.0)
                                    .gap(2)
                                    .items_center()
                                    .justify_end()
                                    .children(|ui| {
                                        if window_control(ui, WindowControl::Minimize) {
                                            ui.minimize_window();
                                        }
                                        if window_control(ui, WindowControl::Close) {
                                            ui.request_close();
                                        }
                                    });
                            });
                        } else {
                            ui.row().w(74.0).items_center().children(|ui| {
                                if back_glass_button(ui) {
                                    back_requested = true;
                                }
                            });
                            ui.row().w_fill().justify_center().children(|ui| {
                                let title = match self.page {
                                    Page::Details => "详情",
                                    Page::Plugins => "插件",
                                    Page::Settings => "设置",
                                    Page::Launcher => "LDoDNS",
                                };
                                let title_color = ui.theme().foreground.alpha(0.9);
                                ui.text(title)
                                    .font_bold()
                                    .text_size(16)
                                    .text_color(title_color);
                            });
                            ui.row()
                                .w(74.0)
                                .gap(2)
                                .items_center()
                                .justify_end()
                                .children(|ui| {
                                    if window_control(ui, WindowControl::Minimize) {
                                        ui.minimize_window();
                                    }
                                    if window_control(ui, WindowControl::Close) {
                                        ui.request_close();
                                    }
                                });
                        }
                    });
                if back_requested {
                    self.page = Page::Launcher;
                }

                match self.page {
                    Page::Launcher => self.ui_launcher(ui),
                    Page::Details => self.ui_details(ui),
                    Page::Plugins => self.ui_plugins(ui),
                    Page::Settings => self.ui_settings(ui),
                }
            });
            self.ui_toast(ui);
        });
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag == TAG_BACKDROP {
            paint_backdrop(frame, rect, self.config.theme == "dark");
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.allow_close {
            return true;
        }
        if self.tray.is_some() {
            self.pending_hide = true;
            false
        } else {
            self.allow_close = true;
            self.quitting = true;
            true
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.quitting {
            self.quit_application(app);
            return;
        }
        if !self.started {
            self.started = true;
            let waker = app.waker();
            self.waker = Some(waker.clone());
            self._instance.wake_with(waker.clone());

            if let Some(bitmap) = self.app_icon.clone() {
                match Tray::new(APP_ID, &bitmap) {
                    Ok(tray) => {
                        let menu = TrayMenu::new()
                            .item(TrayItem::new("open", "打开主窗口"))
                            .separator()
                            .item(TrayItem::new("quit", "退出程序"));
                        tray.set_tooltip("LDoDNS");
                        tray.set_menu(&menu);
                        tray.wake_with(waker.clone());
                        self.tray = Some(tray);
                    }
                    Err(err) => eprintln!("tray unavailable: {err}"),
                }
            }
            let mut options = Options::new("LDoDNS")
                .locale(Locale::zh_cn())
                .size(760.0, 560.0)
                .min_size(600.0, 460.0)
                .resizable(true)
                .decorations(false)
                .centered()
                .visible(!self.start_in_tray)
                .app_id(APP_ID);
            if let Some(icon) = self.app_icon.clone() {
                options = options.icon(icon);
            }
            app.open_window(Window::MAIN, options);

            let sender = self.sender.clone();
            let paths = self.paths.clone();
            let poll_waker = waker.clone();
            let heartbeat_flag = self.lease_active.clone();
            let heartbeat_pid = std::process::id();
            // 单线程同时负责 UI 租约心跳与运行态轮询；仅在状态/日志真正变化时唤醒界面，
            // 避免空闲时每秒重绘和无意义地复制日志。
            thread::spawn(move || {
                let mut last_status_key: Option<(bool, Option<u32>, Option<String>)> = None;
                let mut last_log_meta: Option<(u64, Option<SystemTime>)> = None;
                loop {
                    if heartbeat_flag.load(Ordering::SeqCst) {
                        let _ = state::touch_ui_lease(&paths, heartbeat_pid);
                    }

                    let mut dirty = false;
                    if let Ok(status) = state::refresh(&paths) {
                        let status_key = (status.running, status.pid, status.last_error.clone());
                        if last_status_key.as_ref() != Some(&status_key) {
                            last_status_key = Some(status_key);
                            let _ = sender.send(Event::Status(status));
                            dirty = true;
                        }
                    }

                    let log_meta = fs::metadata(&paths.runtime_log_path)
                        .ok()
                        .map(|meta| (meta.len(), meta.modified().ok()));
                    if log_meta != last_log_meta {
                        last_log_meta = log_meta;
                        let logs = if log_meta.is_some() {
                            runtime_log::read_recent_lines(&paths, 40).unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let _ = sender.send(Event::Logs(logs));
                        dirty = true;
                    }

                    if dirty {
                        poll_waker.wake();
                    }
                    thread::sleep(Duration::from_secs(1));
                }
            });

            let sender = self.sender.clone();
            let update_waker = waker.clone();
            let background_config_path = self.config_path.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(5));
                let mut last_checked_unix: Option<u64> = None;
                loop {
                    let now_unix = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    // 每 10 分钟按系统时钟复查一次：满 24 小时或时钟回拨才真正请求网络。
                    let due = match last_checked_unix {
                        None => true,
                        Some(prev) => {
                            now_unix < prev || now_unix.saturating_sub(prev) >= 24 * 60 * 60
                        }
                    };
                    if due && ldodns_update::enabled() && ldodns_update::is_installed() {
                        last_checked_unix = Some(now_unix);
                        let accelerate = AppConfig::load_or_create(&background_config_path)
                            .map(|config| config.update_accelerate)
                            .unwrap_or(true);
                        let result =
                            ldodns_update::check_latest(accelerate).map_err(|e| format!("{e:#}"));
                        if let Ok(Some(ref item)) = result
                            && ldodns_update::version_newer(item.version.trim(), VERSION.trim())
                        {
                            let _ = sender.send(Event::UpdateChecked(result));
                            update_waker.wake();
                        }
                    }
                    thread::sleep(Duration::from_secs(10 * 60));
                }
            });

            // 每次启动默认自动加速；仅在尚未运行时发起启动，已运行时保持现状。
            if self.auto_start_pending {
                self.auto_start_pending = false;
                if !self.status.running && self.busy.is_none() {
                    self.begin_action("start");
                }
            }
        }

        if self.pending_hide {
            self.pending_hide = false;
            app.hide_window(Window::MAIN);
        }

        for activation in self._instance.activations() {
            let _ = activation;
            self.start_in_tray = false;
            app.show_window(Window::MAIN);
            app.focus_window(Window::MAIN);
        }

        if let Some(tray) = &self.tray {
            let events: Vec<_> = tray.events().collect();
            for event in events {
                match event {
                    TrayEvent::Clicked => {
                        self.start_in_tray = false;
                        app.show_window(Window::MAIN);
                        app.focus_window(Window::MAIN);
                    }
                    TrayEvent::Menu(id) if id == "open" => {
                        self.start_in_tray = false;
                        app.show_window(Window::MAIN);
                        app.focus_window(Window::MAIN);
                    }
                    TrayEvent::Menu(id) if id == "quit" => {
                        self.quitting = true;
                    }

                    _ => {}
                }
            }
        }

        while let Ok(event) = self.receiver.try_recv() {
            match event {
                Event::Status(status) => {
                    if self.busy.is_none() {
                        self.status = status;
                    }
                }
                Event::Logs(logs) => self.logs = logs,
                Event::UpdateChecked(result) => self.handle_update_checked(result),
                Event::UpdateProgress(percent) => {
                    if let UpdateUi::Downloading {
                        percent: current, ..
                    } = &mut self.update
                    {
                        *current = percent.min(100);
                    }
                }
                Event::UpdateDownloaded { item, result } => match result {
                    Ok(downloaded) => self.update = UpdateUi::Ready(downloaded),
                    Err(error) => {
                        self.update = UpdateUi::DownloadFailed { item, error };
                    }
                },
                Event::UpdateLaunch { downloaded, result } => {
                    self.busy = None;
                    match result {
                        Ok(()) => self.quitting = true,
                        Err(error) => {
                            self.update = UpdateUi::InstallFailed { downloaded, error };
                        }
                    }
                }
                Event::AutostartDone { enabled, result } => {
                    self.autostart_busy = false;
                    match result {
                        Ok(()) => {
                            self.show_toast(if enabled {
                                "已开启开机自启动"
                            } else {
                                "已关闭开机自启动"
                            });
                        }
                        Err(err) => {
                            // 计划任务或注册表更新失败时回滚开关状态，避免显示为已生效。
                            self.config.autostart = !enabled;
                            let _ = save_config(&self.config_path, &self.config);
                            self.show_toast(format!("设置开机自启动失败：{err}"));
                        }
                    }
                }
                Event::ActionDone { action, result } => {
                    // 动作线程已经完成状态文件/进程收尾，先同步真实状态再解除 busy，
                    // 避免停止成功后轮询还没刷新，界面先闪回“加速中”再变“开始加速”。
                    if let Ok(status) = state::refresh(&self.paths) {
                        self.status = status;
                    }
                    if result.is_ok() {
                        if action == "stop" || action == "cleanup" {
                            self.status.running = false;
                            self.status.pid = None;
                        } else if action == "start" {
                            self.status.running = true;
                        }
                    }
                    if self.busy == Some(action) {
                        self.busy = None;
                    }
                    match result {
                        Ok(()) => {
                            if action == "start" || action == "plugin" {
                                self.lease_active.store(true, Ordering::SeqCst);
                            } else if action == "stop" || action == "cleanup" {
                                self.lease_active.store(false, Ordering::SeqCst);
                                let _ = state::clear_ui_lease(&self.paths);
                            }
                            let msg = format!("{}完成", action_label(action));
                            if matches!(action, "start" | "stop") {
                                self.title_notice = Some((msg, Instant::now()));
                            } else {
                                self.show_toast(msg);
                            }
                        }
                        Err(err) => {
                            if action == "start" || action == "plugin" {
                                self.lease_active.store(false, Ordering::SeqCst);
                                let _ = state::clear_ui_lease(&self.paths);
                                // 托盘静默自启失败时不能把错误藏起来，恢复显示主窗口。
                                if self.start_in_tray {
                                    self.start_in_tray = false;
                                    app.show_window(Window::MAIN);
                                    app.focus_window(Window::MAIN);
                                }
                            }
                            self.show_toast(format!("{}失败：{}", action_label(action), err));
                        }
                    }
                }
            }
        }

        // 托盘退出或更新退出可能在本帧内才设置 quitting；立即收尾，避免等下一次事件（表现为需要点两次）。
        if self.quitting {
            self.quit_application(app);
        }
    }
}

fn action_label(action: &str) -> &'static str {
    match action {
        "start" => "启动加速",
        "stop" => "停止加速",
        "clean_hosts" => "清理 hosts",
        "restore_hosts" => "恢复 hosts",
        "uninstall_cert" => "卸载证书",
        "cleanup" => "清理环境",
        "plugin" => "应用插件",
        "update" => "重启更新",
        _ => "操作",
    }
}

fn save_config(path: &Path, config: &AppConfig) -> Result<()> {
    let text = toml::to_string_pretty(config).context("序列化配置")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text).context("写入配置")?;
    Ok(())
}

fn ios_section(ui: &mut Ui<'_>, title: &str, children: impl FnOnce(&mut Ui<'_>)) {
    let muted = ui.theme().muted_foreground;
    ui.column().w_fill().gap(8).children(|ui| {
        ui.row().w_fill().px(16).children(|ui| {
            ui.text(title).text_size(12.5).font_bold().text_color(muted);
        });
        ios_group(ui, children);
    });
}

fn ios_group(ui: &mut Ui<'_>, children: impl FnOnce(&mut Ui<'_>)) {
    let theme = ui.theme();
    let surface = if theme.is_dark() {
        Color::hex(0x242B3B).alpha(0.88)
    } else {
        Color::hex(0xFFFFFF).alpha(0.84)
    };
    ui.column()
        .w_fill()
        .rounded(20.0)
        .bg(surface)
        .border(1.0, glass_border(&theme))
        .shadow(18, 6, glass_shadow(&theme))
        .children(children);
}

fn ios_row(ui: &mut Ui<'_>, children: impl FnOnce(&mut Ui<'_>)) {
    ios_row_disabled(ui, false, children);
}

fn ios_row_disabled(ui: &mut Ui<'_>, disabled: bool, children: impl FnOnce(&mut Ui<'_>)) {
    ui.row()
        .w_fill()
        .min_h(50.0)
        .items_center()
        .justify_between()
        .gap(12)
        .px(16)
        .py(9)
        .disabled(disabled)
        .children(children);
}

fn ios_divider(ui: &mut Ui<'_>) {
    let border = ui.theme().border;
    ui.row().w_fill().pl(16).children(|ui| {
        ui.row().w_fill().h(1.0).bg(border);
    });
}

fn chevron_right(ui: &mut Ui<'_>, color: Color) {
    ui.canvas(16.0, 16.0).pointer_events_none().paint(move |p| {
        p.icon(
            IconName::ChevronRight,
            Rect::new(1.0, 1.0, 14.0, 14.0),
            color,
        );
    });
}

fn ios_action_row(ui: &mut Ui<'_>, label: &str, danger: bool) -> bool {
    let theme = ui.theme();
    let (_, response) = ui
        .row()
        .w_fill()
        .min_h(50.0)
        .items_center()
        .justify_between()
        .gap(12)
        .px(16)
        .py(9)
        .children_with_response(|ui| {
            ui.text(label).text_size(15.0).text_color(if danger {
                theme.danger
            } else {
                theme.foreground
            });
            ui.row().items_center().gap(2).children(|ui| {
                chevron_right(ui, theme.muted_foreground.alpha(0.72));
            });
        });
    if response.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    response.clicked()
}

fn glass_border(theme: &Theme) -> Color {
    if theme.is_dark() {
        Color::hex(0xFFFFFF).alpha(0.12)
    } else {
        Color::hex(0xFFFFFF).alpha(0.88)
    }
}

fn glass_shadow(theme: &Theme) -> Color {
    if theme.is_dark() {
        Color::hex(0x000000).alpha(0.38)
    } else {
        Color::hex(0xA65E2A).alpha(0.12)
    }
}

/// 阳光感背景：暖金主光 + 蜜桃橙 + 右下天空蓝，半透明卡片能透出层次。
fn paint_backdrop(frame: &mut Frame<'_>, rect: Rect, dark: bool) {
    let base = if dark {
        Color::hex(0x10141F)
    } else {
        Color::hex(0xFFF5E6)
    };
    frame.rect(rect, base);
    let clip = rect;
    let big = rect.w.max(rect.h) * 0.95;

    // 左上暖阳光晕
    let sun = Color::hex(0xFFB23F);
    let sun_a = if dark { 0.24 } else { 0.46 };
    frame.fill_gradient(
        Rect::new(rect.x - big * 0.28, rect.y - big * 0.50, big, big),
        big * 0.5,
        GradientShape::Radial,
        &[
            ColorStop::new(sun.alpha(sun_a), 0.0),
            ColorStop::new(sun.alpha(sun_a * 0.42), 0.48),
            ColorStop::new(sun.alpha(0.0), 1.0),
        ],
        clip,
    );

    // 右上蜜桃橙柔光
    let peach = Color::hex(0xFF8C5A);
    let peach_a = if dark { 0.14 } else { 0.22 };
    let second = big * 0.80;
    frame.fill_gradient(
        Rect::new(
            rect.right() - second * 0.62,
            rect.y - second * 0.46,
            second,
            second,
        ),
        second * 0.5,
        GradientShape::Radial,
        &[
            ColorStop::new(peach.alpha(peach_a), 0.0),
            ColorStop::new(peach.alpha(peach_a * 0.36), 0.5),
            ColorStop::new(peach.alpha(0.0), 1.0),
        ],
        clip,
    );

    // 右下晴空蓝柔光
    let sky = Color::hex(0x5AB0FF);
    let sky_a = if dark { 0.20 } else { 0.26 };
    let third = big * 0.90;
    frame.fill_gradient(
        Rect::new(
            rect.right() - third * 0.66,
            rect.bottom() - third * 0.54,
            third,
            third,
        ),
        third * 0.5,
        GradientShape::Radial,
        &[
            ColorStop::new(sky.alpha(sky_a), 0.0),
            ColorStop::new(sky.alpha(sky_a * 0.38), 0.50),
            ColorStop::new(sky.alpha(0.0), 1.0),
        ],
        clip,
    );

    // 左下一点浅黄，避免背景发灰
    let cream = Color::hex(0xFFE08A);
    let cream_a = if dark { 0.08 } else { 0.16 };
    let fourth = big * 0.55;
    frame.fill_gradient(
        Rect::new(
            rect.x - fourth * 0.40,
            rect.bottom() - fourth * 0.60,
            fourth,
            fourth,
        ),
        fourth * 0.5,
        GradientShape::Radial,
        &[
            ColorStop::new(cream.alpha(cream_a), 0.0),
            ColorStop::new(cream.alpha(0.0), 1.0),
        ],
        clip,
    );
}

/// 液态玻璃返回按钮：半透明渐变玻璃体、白色高光边缘与顶部折射亮斑，替代子页面左上角的 logo 位。
fn back_glass_button(ui: &mut Ui<'_>) -> bool {
    let dark = ui.theme().is_dark();
    ui.canvas(32.0, 32.0)
        .rounded(16.0)
        .aria_role(Role::Button)
        .aria_label("返回")
        .paint(move |p| {
            let (w, h) = p.size();
            let theme = *p.theme();
            let response = p.response();
            let hovered = response.hovered();
            let pressed = response.pressed();
            let white = Color::hex(0xFFFFFF);
            let lift = if pressed {
                -0.14
            } else if hovered {
                0.08
            } else {
                0.0
            };
            let alpha = |value: f32| (value + lift).clamp(0.0, 1.0);

            // 底部柔和投影
            p.rounded(
                Rect::new(1.0, 1.8, w - 2.0, h - 2.0),
                (h - 2.0) / 2.0,
                Color::hex(0x5A2E10).alpha(if dark { 0.32 } else { 0.14 }),
            );
            // 玻璃边缘
            let rim = if dark {
                white.alpha(if hovered { 0.34 } else { 0.18 })
            } else {
                white.alpha(if hovered { 0.95 } else { 0.74 })
            };
            p.rounded(Rect::new(0.5, 0.5, w - 1.0, h - 1.0), 15.5, rim);

            // 玻璃主体：自上而下的透光渐变，底部透出一点主题暖色
            let body = Rect::new(1.25, 1.25, w - 2.5, h - 2.5);
            let body_radius = (h - 2.5) / 2.0;
            let stops = if dark {
                [
                    ColorStop::new(white.alpha(alpha(0.18)), 0.0),
                    ColorStop::new(white.alpha(alpha(0.06)), 0.55),
                    ColorStop::new(theme.accent.alpha(0.22), 1.0),
                ]
            } else {
                [
                    ColorStop::new(white.alpha(alpha(0.50)), 0.0),
                    ColorStop::new(white.alpha(alpha(0.18)), 0.52),
                    ColorStop::new(theme.accent.alpha(0.14), 1.0),
                ]
            };
            p.fill_gradient(body, body_radius, GradientShape::Linear(90.0), &stops);

            // 顶部液态高光与内缘亮斑
            let gloss = Rect::new(4.5, 2.2, w - 9.0, 10.5);
            p.fill_gradient(
                gloss,
                6.0,
                GradientShape::Linear(90.0),
                &[
                    ColorStop::new(white.alpha(if dark { 0.18 } else { 0.55 }), 0.0),
                    ColorStop::new(white.alpha(0.0), 1.0),
                ],
            );
            p.line(
                (9.5, 3.0),
                (w - 9.5, 3.0),
                1.0,
                white.alpha(if dark { 0.22 } else { 0.78 }),
            );
            // 底部折射亮边，让玻璃有液态透镜的厚度
            let caustic = Rect::new(5.0, h - 9.0, w - 10.0, 5.5);
            p.fill_gradient(
                caustic,
                3.0,
                GradientShape::Linear(90.0),
                &[
                    ColorStop::new(white.alpha(0.0), 0.0),
                    ColorStop::new(white.alpha(if dark { 0.14 } else { 0.32 }), 1.0),
                ],
            );

            let icon_color = theme.foreground.alpha(if hovered { 0.95 } else { 0.82 });
            p.icon(
                IconName::ChevronLeft,
                Rect::new((w - 15.0) / 2.0, (h - 15.0) / 2.0, 15.0, 15.0),
                icon_color,
            );
        })
        .clicked()
}

/// 首页中央的大按钮：开始/停止二合一，用自绘渐变圆盘呈现阳光感与运行状态。
fn big_action_button(ui: &mut Ui<'_>, running: bool, busy: Option<&'static str>) -> bool {
    let phase = action_phase(running, busy);
    let clickable = matches!(phase, ActionPhase::Idle | ActionPhase::Running);
    let label = match phase {
        ActionPhase::Starting => "正在启动",
        ActionPhase::Stopping => "停止加速中",
        ActionPhase::Working => "处理中",
        ActionPhase::Running => "加速中",
        ActionPhase::Idle => "开始加速",
    };
    let dark = ui.theme().is_dark();
    let now = ui.elapsed().as_secs_f32();
    if phase != ActionPhase::Idle {
        // 启动/停止需要快速反馈，运行态用较低帧率绘制呼吸与扩散环，避免常驻高占用。
        let delay = if phase == ActionPhase::Running {
            50
        } else {
            16
        };
        ui.request_repaint_after(Duration::from_millis(delay));
    }
    let response = ui
        .canvas(264.0, 264.0)
        .rounded(132.0)
        .aria_role(Role::Button)
        .aria_label(label)
        .paint(move |p| {
            let (w, h) = p.size();
            let (cx, cy) = (w / 2.0, h / 2.0);
            let response = p.response();
            let hovered = response.hovered() && clickable;
            let pressed = response.pressed() && clickable;
            let active = phase != ActionPhase::Idle;
            let running_phase = phase == ActionPhase::Running;
            let breath = if active {
                let speed = if running_phase { 2.4 } else { 5.0 };
                (now * speed).sin() * 0.5 + 0.5
            } else {
                0.0
            };
            let mut scale = if pressed {
                0.97
            } else if hovered {
                1.025
            } else {
                1.0
            };
            if running_phase {
                scale += breath * 0.012;
            } else if matches!(phase, ActionPhase::Starting | ActionPhase::Stopping) {
                scale += breath * 0.008;
            }
            let r = 94.0 * scale;

            let (glow, c0, c1, c2, ink) = match phase {
                ActionPhase::Running => {
                    if pressed {
                        (0x45D68D, 0xA8E8C8, 0x4CD698, 0x14965F, 0x083B26)
                    } else if hovered {
                        (0x5FE0A1, 0xE4FFF0, 0x94F2C2, 0x2BC482, 0x083B26)
                    } else {
                        (0x45D68D, 0xD8FFE9, 0x7CEBB5, 0x22B573, 0x0B4028)
                    }
                }
                ActionPhase::Stopping => {
                    // 停止使用暖珊瑚色，和橙色的启动状态区分开。
                    (0xFF7A5C, 0xFFE4D8, 0xFF9A7E, 0xDA533C, 0x4A1509)
                }
                ActionPhase::Idle | ActionPhase::Starting | ActionPhase::Working => {
                    if pressed {
                        (0xFFB347, 0xFFE39A, 0xFFB347, 0xE2711F, 0x4A2506)
                    } else if hovered {
                        (0xFFC563, 0xFFF7CF, 0xFFD06B, 0xFF9838, 0x4A2506)
                    } else {
                        (0xFFB347, 0xFFF3B8, 0xFFC15A, 0xFF8A2B, 0x4A2506)
                    }
                }
            };

            let halo =
                (if dark { 0.24 } else { 0.30 }) * if active { 0.82 + 0.18 * breath } else { 1.0 };
            let halo_r = 128.0 + if running_phase { breath * 2.0 } else { 0.0 };
            p.fill_gradient(
                Rect::new(cx - halo_r, cy - halo_r, halo_r * 2.0, halo_r * 2.0),
                halo_r,
                GradientShape::Radial,
                &[
                    ColorStop::new(Color::hex(glow).alpha(halo * 0.20), 0.0),
                    ColorStop::new(Color::hex(glow).alpha(halo * 0.80), 0.72),
                    ColorStop::new(Color::hex(glow).alpha(halo * 0.34), 0.88),
                    ColorStop::new(Color::hex(glow).alpha(0.0), 1.0),
                ],
            );

            // 运行态用向外扩散的绿色波纹表示持续加速，与启动/停止的单段旋转环区分。
            if running_phase {
                for index in 0..2 {
                    let progress = (now * 0.55 + index as f32 * 0.5).fract();
                    let ring_r = r + 3.0 + progress * 28.0;
                    let alpha = (1.0 - progress).powf(1.7) * if dark { 0.42 } else { 0.58 };
                    p.circle((cx, cy), ring_r, 2.4, Color::hex(glow).alpha(alpha));
                }
            }

            p.fill_gradient(
                Rect::new(cx - r, cy - r, r * 2.0, r * 2.0),
                r,
                GradientShape::Radial,
                &[
                    ColorStop::new(Color::hex(c0), 0.0),
                    ColorStop::new(Color::hex(c1), 0.56),
                    ColorStop::new(Color::hex(c2), 1.0),
                ],
            );

            // 顶部玻璃高光：控制在圆盘内部，避免高光越出按钮边缘。
            let gloss_w = r * 1.18;
            let gloss_h = r * 0.52;
            p.fill_gradient(
                Rect::new(cx - gloss_w / 2.0, cy - r * 0.76, gloss_w, gloss_h),
                gloss_h / 2.0,
                GradientShape::Linear(90.0),
                &[
                    ColorStop::new(
                        Color::hex(0xFFFFFF).alpha(if dark { 0.18 } else { 0.28 }),
                        0.0,
                    ),
                    ColorStop::new(Color::hex(0xFFFFFF).alpha(0.0), 1.0),
                ],
            );
            p.circle(
                (cx, cy),
                r - 1.2,
                1.4,
                Color::hex(0xFFFFFF).alpha(if dark { 0.34 } else { 0.70 }),
            );

            // 启动/停止/其他后台动作：外圈轨道加旋转弧线，启动顺时针、停止逆时针。
            if matches!(
                phase,
                ActionPhase::Starting | ActionPhase::Stopping | ActionPhase::Working
            ) {
                let ring_r = r + 15.0;
                let track = if dark {
                    Color::hex(0xFFFFFF).alpha(0.16)
                } else {
                    Color::hex(glow).alpha(0.24)
                };
                p.circle((cx, cy), ring_r, 6.0, track);
                let (start, sweep) = match phase {
                    ActionPhase::Starting => (now * 5.0, 1.7),
                    ActionPhase::Stopping => (-now * 5.0, 1.7),
                    _ => (now * 4.0, 1.3),
                };
                // 浅色背景下用同色系深色弧线，避免奶白弧线融进浅色玻璃背景。
                let ring_color = if dark {
                    Color::hex(0xFFF8E0).alpha(0.96)
                } else {
                    match phase {
                        ActionPhase::Stopping => Color::hex(0xD94F3A),
                        _ => Color::hex(0xF07A1A),
                    }
                };
                let mut arc = UiPath::new();
                let steps = 28;
                for index in 0..=steps {
                    let t = index as f32 / steps as f32;
                    let angle = start + sweep * t;
                    let (px, py) = (cx + ring_r * angle.cos(), cy + ring_r * angle.sin());
                    if index == 0 {
                        arc.move_to(px, py);
                    } else {
                        arc.line_to(px, py);
                    }
                }
                p.stroke_path(&arc, StrokeStyle::new(6.0).cap(LineCap::Round), ring_color);
            }

            let ink = Color::hex(ink);
            if matches!(phase, ActionPhase::Idle | ActionPhase::Running) {
                let icon_cy = cy - 21.0;
                if running {
                    let bar = 24.0;
                    p.rounded(
                        Rect::new(cx - 13.0, icon_cy - bar / 2.0, 8.0, bar),
                        3.0,
                        ink,
                    );
                    p.rounded(Rect::new(cx + 5.0, icon_cy - bar / 2.0, 8.0, bar), 3.0, ink);
                } else {
                    let mut play = UiPath::new();
                    play.move_to(cx - 8.0, icon_cy - 13.0);
                    play.line_to(cx - 8.0, icon_cy + 13.0);
                    play.line_to(cx + 13.0, icon_cy);
                    play.close();
                    p.fill_path(&play, FillRule::NonZero, ink);
                }
            }

            let loading = matches!(
                phase,
                ActionPhase::Starting | ActionPhase::Stopping | ActionPhase::Working
            );
            let font = Font::ui(if loading { 20.0 } else { 23.0 }).bold();
            let text_w = p.measure(font, label);
            let text_y = if loading { cy - 12.0 } else { cy + 8.0 };
            p.text(font, (cx - text_w / 2.0, text_y), label, ink);
        });
    if response.hovered() && clickable {
        ui.set_cursor(CursorIcon::Pointer);
    }
    response.clicked() && clickable
}

fn ui_status_caption(
    ui: &mut Ui<'_>,
    running: bool,
    pid: Option<u32>,
    busy: Option<&'static str>,
    error: Option<&str>,
) {
    let theme = ui.theme();
    if let Some(err) = error
        && !err.is_empty()
        && busy.is_none()
        && !running
    {
        ui.text(err).text_sm().text_color(theme.danger);
        return;
    }
    let (label, dot, pulse) = if let Some(kind) = busy {
        (
            match kind {
                "stop" => "停止加速中…".to_string(),
                "start" => "正在启动…".to_string(),
                _ => "处理中…".to_string(),
            },
            theme.muted_foreground,
            true,
        )
    } else if running {
        (
            pid.map(|value| format!("PID {value}"))
                .unwrap_or_else(|| "运行中".to_string()),
            theme.success,
            true,
        )
    } else {
        (
            "未加速".to_string(),
            theme.muted_foreground.alpha(0.55),
            false,
        )
    };
    let dot = if pulse {
        let breath = ui.elapsed().as_secs_f32() * 3.5;
        dot.alpha(0.42 + 0.58 * (breath.sin() * 0.5 + 0.5))
    } else {
        dot
    };
    ui.row().items_center().gap(7).children(|ui| {
        ui.canvas(7.0, 7.0).pointer_events_none().paint(move |p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), w / 2.0, dot);
        });
        ui.text(label).text_sm().text_color(theme.muted_foreground);
    });
}

fn paint_update_progress(p: &mut cpui::Painter<'_>, percent: u8) {
    let (w, h) = p.size();
    let (cx, cy) = (w / 2.0, h / 2.0);
    let radius = (w.min(h) / 2.0 - 1.8).max(1.0);
    let color = p.theme().accent;
    p.circle((cx, cy), radius, 1.8, color.alpha(0.28));
    let fraction = percent.min(100) as f32 / 100.0;
    if fraction <= 0.0 {
        return;
    }
    let steps = ((fraction * 32.0).ceil() as usize).max(2);
    let mut arc = UiPath::new();
    let start = -std::f32::consts::FRAC_PI_2;
    for index in 0..=steps {
        let t = index as f32 / steps as f32;
        let angle = start + fraction * std::f32::consts::TAU * t;
        let (x, y) = (cx + radius * angle.cos(), cy + radius * angle.sin());
        if index == 0 {
            arc.move_to(x, y);
        } else {
            arc.line_to(x, y);
        }
    }
    p.stroke_path(&arc, StrokeStyle::new(1.8).cap(LineCap::Round), color);
}

enum UpdateBadgeIcon {
    Icon(IconName),
    Progress(u8),
}

fn update_status_button(ui: &mut Ui<'_>, update: &UpdateUi, busy: bool) -> bool {
    let theme = ui.theme();
    let (icon, ink, fill, label) = match update {
        UpdateUi::Idle => return false,
        UpdateUi::Checking => (
            UpdateBadgeIcon::Icon(IconName::Refresh),
            theme.muted_foreground,
            theme.muted.alpha(0.55),
            "检查中".to_string(),
        ),
        UpdateUi::Available(_) => (
            UpdateBadgeIcon::Icon(IconName::DownloadLine),
            theme.accent,
            theme.accent.alpha(0.14),
            "更新".to_string(),
        ),
        UpdateUi::Downloading { percent, .. } => (
            UpdateBadgeIcon::Progress(*percent),
            theme.accent,
            theme.accent.alpha(0.14),
            format!("{percent}%"),
        ),
        UpdateUi::Ready(_) => (
            UpdateBadgeIcon::Icon(IconName::Refresh),
            theme.accent_foreground,
            theme.accent,
            "重新启动".to_string(),
        ),
        UpdateUi::DownloadFailed { .. }
        | UpdateUi::InstallFailed { .. }
        | UpdateUi::CheckFailed(_) => (
            UpdateBadgeIcon::Icon(IconName::Warning),
            theme.danger,
            theme.danger.alpha(0.14),
            "重试".to_string(),
        ),
    };
    let actionable = !matches!(update, UpdateUi::Checking | UpdateUi::Downloading { .. })
        && !(busy && matches!(update, UpdateUi::Ready(_) | UpdateUi::InstallFailed { .. }));
    let min_width = if matches!(icon, UpdateBadgeIcon::Progress(_)) {
        64.0
    } else {
        0.0
    };
    let response = ui
        .row()
        .h(30.0)
        .min_w(min_width)
        .items_center()
        .justify_center()
        .gap(5)
        .px(10)
        .rounded(15)
        .bg(fill)
        .children_with_response(|ui| {
            ui.canvas(14.0, 14.0)
                .pointer_events_none()
                .paint(move |p| match icon {
                    UpdateBadgeIcon::Icon(name) => {
                        let (w, h) = p.size();
                        let size = 12.0;
                        p.icon(
                            name,
                            Rect::new((w - size) / 2.0, (h - size) / 2.0, size, size),
                            ink,
                        );
                    }
                    UpdateBadgeIcon::Progress(percent) => paint_update_progress(p, percent),
                });
            ui.text(label).font_bold().text_size(12.5).text_color(ink);
        })
        .1;
    ui.tooltip(&response, update_tooltip(update));
    if actionable && (response.hovered() || response.pressed()) {
        ui.set_cursor(CursorIcon::Pointer);
    }
    actionable && response.clicked()
}

fn update_tooltip(update: &UpdateUi) -> String {
    match update {
        UpdateUi::Checking => "正在检查更新…".to_string(),
        UpdateUi::Available(item) => format!("有可用的新版本：{}", item.version),
        UpdateUi::Downloading { item, percent } => {
            format!("正在下载 {}：{percent}%", item.version)
        }
        UpdateUi::Ready(downloaded) => {
            format!("新版本 {} 已就绪，点击重启更新", downloaded.version)
        }
        UpdateUi::DownloadFailed { item, error } => {
            format!("下载 {} 失败：{error}；点击重试", item.version)
        }
        UpdateUi::InstallFailed { downloaded, error } => {
            format!("安装 {} 失败：{error}；点击重试", downloaded.version)
        }
        UpdateUi::CheckFailed(error) => format!("检查更新失败：{error}；点击重试"),
        UpdateUi::Idle => String::new(),
    }
}

fn corner_icon_button(ui: &mut Ui<'_>, icon: IconName, label: &'static str) -> bool {
    let theme = ui.theme();
    ui.canvas(30.0, 30.0)
        .rounded(15.0)
        .aria_role(Role::Button)
        .aria_label(label)
        .paint(move |p| {
            let (w, h) = p.size();
            let response = p.response();
            if response.hovered() || response.pressed() {
                let bg = theme
                    .foreground
                    .alpha(if response.pressed() { 0.12 } else { 0.06 });
                p.rounded(Rect::new(0.0, 0.0, w, h), 15.0, bg);
            }
            let fg = if response.hovered() {
                theme.foreground.alpha(0.88)
            } else {
                theme.muted_foreground
            };
            let size = 18.0;
            p.icon(
                icon,
                Rect::new((w - size) / 2.0, (h - size) / 2.0, size, size),
                fg,
            );
        })
        .clicked()
}

#[derive(Clone, Copy)]
enum WindowControl {
    Minimize,
    Close,
}

fn window_control(ui: &mut Ui<'_>, control: WindowControl) -> bool {
    let theme = ui.theme();
    let is_close = matches!(control, WindowControl::Close);
    let label = if is_close { "关闭" } else { "最小化" };
    ui.canvas(36.0, 30.0)
        .rounded(10.0)
        .aria_role(Role::Button)
        .aria_label(label)
        .paint(move |p| {
            let (w, h) = p.size();
            let response = p.response();
            if response.hovered() || response.pressed() {
                let bg = if is_close {
                    Color::hex(0xFF5F57).alpha(if response.pressed() { 0.28 } else { 0.16 })
                } else {
                    theme
                        .foreground
                        .alpha(if response.pressed() { 0.14 } else { 0.07 })
                };
                p.rounded(Rect::new(0.0, 0.0, w, h), 10.0, bg);
            }
            let fg = if is_close && response.hovered() {
                if theme.is_dark() {
                    Color::hex(0xFF7B72)
                } else {
                    Color::hex(0xD0352B)
                }
            } else {
                theme.foreground.alpha(0.72)
            };
            let (cx, cy) = (w / 2.0, h / 2.0);
            if is_close {
                let d = 5.0;
                p.line((cx - d, cy - d), (cx + d, cy + d), 1.7, fg);
                p.line((cx - d, cy + d), (cx + d, cy - d), 1.7, fg);
            } else {
                p.line((cx - 6.0, cy), (cx + 6.0, cy), 1.7, fg);
            }
        })
        .clicked()
}

/// 暖色阳光浅色主题：奶油底、蜜桃橙强调色、柔和圆角与半透明表面。
fn light_theme() -> Theme {
    Theme {
        background: Color::hex(0xFFF7EA),
        foreground: Color::hex(0x2A2118),
        surface: Color::hex(0xFFFFFF),
        muted: Color::hex(0xFFF0DE),
        muted_foreground: Color::hex(0x8C7A6B),
        border: Color::hex(0xF2E2CF),
        border_strong: Color::hex(0xE6CBB0),
        accent: Color::hex(0xF97316),
        accent_hover: Color::hex(0xFB8C3A),
        accent_active: Color::hex(0xEA580C),
        accent_foreground: Color::hex(0xFFFFFF),
        secondary: Color::hex(0xFFF1E0),
        secondary_foreground: Color::hex(0x5A4634),
        danger: Color::hex(0xE5484D),
        danger_hover: Color::hex(0xF2555A),
        danger_active: Color::hex(0xD13C41),
        danger_foreground: Color::hex(0xFFFFFF),
        success: Color::hex(0x2FBF71),
        success_foreground: Color::hex(0xFFFFFF),
        warning: Color::hex(0xF59E0B),
        warning_foreground: Color::hex(0x3A2200),
        ring: Color::hex(0xF97316).alpha(0.28),
        shadow: Color::hex(0x8A5A2B).alpha(0.14),
        scrim: Color::hex(0x2A2118).alpha(0.28),
        tooltip: Color::hex(0x2A2118),
        tooltip_foreground: Color::hex(0xFFF7EA),
        selection: Color::hex(0xF97316).alpha(0.22),
        radius_sm: 8.0,
        radius: 14.0,
        radius_lg: 26.0,
        control_height_sm: 28.0,
        control_height: 36.0,
        control_height_lg: 44.0,
        row_height: 34.0,
        ..Theme::light()
    }
}

/// 深色主题：深蓝夜色加琥珀暖光，保持与浅色一致的圆角和层级。
fn dark_theme() -> Theme {
    Theme {
        background: Color::hex(0x12151F),
        foreground: Color::hex(0xF6EFE6),
        surface: Color::hex(0x1E2432),
        muted: Color::hex(0x262D3D),
        muted_foreground: Color::hex(0xA7A5B3),
        border: Color::hex(0x343B4C),
        border_strong: Color::hex(0x4C556B),
        accent: Color::hex(0xFFB454),
        accent_hover: Color::hex(0xFFC470),
        accent_active: Color::hex(0xF0A03E),
        accent_foreground: Color::hex(0x2B1A00),
        secondary: Color::hex(0x2A3142),
        secondary_foreground: Color::hex(0xF6EFE6),
        danger: Color::hex(0xFF6B6B),
        danger_hover: Color::hex(0xFF8585),
        danger_active: Color::hex(0xE55353),
        danger_foreground: Color::hex(0x2B0B0B),
        success: Color::hex(0x4ADE80),
        success_foreground: Color::hex(0x052E16),
        warning: Color::hex(0xFBBF24),
        warning_foreground: Color::hex(0x2B1A00),
        ring: Color::hex(0xFFB454).alpha(0.35),
        shadow: Color::hex(0x000000).alpha(0.48),
        scrim: Color::hex(0x000000).alpha(0.56),
        tooltip: Color::hex(0xF6EFE6),
        tooltip_foreground: Color::hex(0x1B1F2B),
        selection: Color::hex(0xFFB454).alpha(0.30),
        radius_sm: 8.0,
        radius: 14.0,
        radius_lg: 26.0,
        control_height_sm: 28.0,
        control_height: 36.0,
        control_height_lg: 44.0,
        row_height: 34.0,
        ..Theme::dark()
    }
}
/// Start the desktop GUI.
pub fn run(config_override: Option<PathBuf>, from_autostart: bool) -> Result<()> {
    let paths = service::resolve_paths(config_override)?;
    let config_path = paths.config_path.clone();
    let config = AppConfig::load_or_create(&config_path)?;
    let install_failure = ldodns_update::take_install_failure(&paths.update_dir);
    ldodns_update::cleanup_old_packages(&paths.update_dir, VERSION.trim());
    let initial_update = match install_failure {
        Some(failure) => UpdateUi::InstallFailed {
            downloaded: failure.downloaded,
            error: failure.error,
        },
        None => UpdateUi::Idle,
    };

    let instance = match SingleInstance::acquire(APP_ID)? {
        Acquired::Held(instance) => instance,
        Acquired::Forwarded => return Ok(()),
    };

    let Some(machine_lock) =
        ldodns_platform::try_acquire_instance_lock(&paths.runtime_dir.join("instance.lock"))?
    else {
        ldodns_platform::show_error_message(
            "LDoDNS",
            "LDoDNS 已在本机其他用户会话中运行，请从该用户的托盘打开窗口。",
        );
        return Ok(());
    };

    let status = state::refresh(&paths).unwrap_or_else(|_| ServiceState::default());
    let (sender, receiver) = mpsc::channel();
    let lease_active = Arc::new(AtomicBool::new(false));

    let initial_appearance = if config.theme == "dark" {
        Appearance::Dark
    } else {
        Appearance::Light
    };

    let edge_draft = config.edge_node.clone().unwrap_or_default();
    let app_icon = Bitmap::from_png(ICON_BYTES).ok();
    let app = LdodnsApp {
        paths,
        config_path,
        config,
        page: Page::Launcher,
        status,
        logs: Vec::new(),
        busy: None,
        autostart_busy: false,
        lease_active,
        sender,
        receiver,
        waker: None,
        started: false,
        pending_hide: false,
        quitting: false,
        allow_close: false,
        _machine_lock: Some(machine_lock),
        _instance: instance,
        tray: None,
        update: initial_update,
        app_icon,
        auto_start_pending: true,
        start_in_tray: from_autostart,
        toast: None,
        title_notice: None,
        edge_draft,
        plugins: ldodns_plugin::discover_default(),
    };

    let options = Options::new("LDoDNS")
        .locale(Locale::zh_cn())
        .size(760.0, 560.0)
        .min_size(600.0, 460.0)
        .centered()
        .visible(!from_autostart)
        .app_id(APP_ID)
        .themes(light_theme(), dark_theme())
        .appearance(initial_appearance);
    cpui::run_in_background(options, app).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}
