//! cpui desktop GUI, tray integration and upgrade flow.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use cpui::accesskit::Role;
use cpui::{
    App, AppControl, Appearance, Color, ColorStop, CursorIcon, Edges, FillRule, Font, Frame,
    GradientShape, IconName, Options, Path as UiPath, Rect, Sizing, Theme, ToastPosition, Ui,
    Waker, Window,
};
use cpui_desktop::{Acquired, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use ldodns_core::config::AppConfig;
use ldodns_core::paths::AppPaths;
use ldodns_core::runtime_log;
use ldodns_core::state::{self, ServiceState};
use ldodns_service as service;
use ldodns_update::{Downloaded, Item};
use ldodns_version::VERSION;

const APP_ID: &str = "io.linuxdo.ldodns";
const ICON_BYTES: &[u8] = include_bytes!("../../../assets/icons/ldodns-64.png");
const TAG_BACKDROP: u32 = 0;

#[derive(Debug)]
enum Event {
    ActionDone {
        action: &'static str,
        result: Result<(), String>,
    },
    Status(ServiceState),
    Logs(Vec<String>),
    UpdateChecked(Result<Option<Item>, String>),
    UpdateDownloaded(Result<Downloaded, String>),
    UpdateLaunch(Result<(), String>),
}

enum UpdateUi {
    Idle,
    Checking,
    Available(Item),
    Downloading(Item),
    Ready(Downloaded),
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Launcher,
    Details,
    Settings,
}

struct LdodnsApp {
    paths: AppPaths,
    config_path: PathBuf,
    config: AppConfig,
    page: Page,
    status: ServiceState,
    logs: Vec<String>,
    busy: Option<&'static str>,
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
    auto_start_pending: bool,
    /// 由开机自启/更新后恢复启动：窗口直接在托盘启动；用户点击托盘或二次启动激活时取消。
    start_in_tray: bool,
    toast: Option<String>,
    /// 网络设置草稿：输入阶段不落盘，点击保存或切换开关时统一提交。
    edge_draft: String,
}

impl LdodnsApp {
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
        self.update = UpdateUi::Checking;
        thread::spawn(move || {
            let result = ldodns_update::check_latest().map_err(|e| format!("{e:#}"));
            let _ = sender.send(Event::UpdateChecked(result));
            waker.wake();
        });
    }

    fn trigger_download(&mut self) {
        let UpdateUi::Available(item) = &self.update else {
            return;
        };
        let item = item.clone();
        let Some(waker) = self.waker.clone() else {
            return;
        };
        let sender = self.sender.clone();
        let dir = self.paths.update_dir.clone();
        self.update = UpdateUi::Downloading(item.clone());
        thread::spawn(move || {
            let result = ldodns_update::download(&item, &dir).map_err(|e| format!("{e:#}"));
            let _ = sender.send(Event::UpdateDownloaded(result));
            waker.wake();
        });
    }

    fn trigger_launch_update(&mut self) {
        let UpdateUi::Ready(downloaded) = &self.update else {
            return;
        };
        let downloaded = downloaded.clone();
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
            let _ = sender.send(Event::UpdateLaunch(result));
            waker.wake();
        });
    }

    fn save_config(&mut self, ui: &mut Ui<'_>) {
        if let Err(err) = save_config(&self.config_path, &self.config) {
            ui.toast(format!("保存配置失败：{err:#}"));
        }
    }

    fn handle_update_checked(&mut self, result: Result<Option<Item>, String>) {
        match result {
            Ok(Some(item)) => {
                if ldodns_update::version_newer(item.version.trim(), VERSION.trim()) {
                    self.update = UpdateUi::Available(item);
                } else {
                    self.update = UpdateUi::Idle;
                    self.toast = Some("当前已是最新版本".to_string());
                }
            }
            Ok(None) => {
                self.update = UpdateUi::Idle;
                self.toast = Some("当前已是最新版本".to_string());
            }
            Err(err) => {
                self.update = UpdateUi::Error(err.clone());
                self.toast = Some(format!("检查更新失败：{err}"));
            }
        }
    }

    fn ui_launcher(&mut self, ui: &mut Ui<'_>) {
        let running = self.status.running;
        let pid = self.status.pid;
        let busy = self.busy;
        let error = self.status.last_error.clone();
        let mut go_details = false;
        let mut go_settings = false;
        let mut click_action = false;

        ui.stack().w_fill().h_fill().children(|ui| {
            // 首页只留中间的大按钮；详情和设置都收进右下角。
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

            if self.has_update_banner() {
                self.ui_update_chip(ui);
            }

            ui.row()
                .absolute()
                .right(18)
                .bottom(12)
                .items_center()
                .gap(2)
                .children(|ui| {
                    // 两个入口只画图标，和背景融为一体；不显示文字或按钮底框。
                    if corner_icon_button(ui, IconName::Info, "详情") {
                        go_details = true;
                    }
                    if corner_icon_button(ui, IconName::Settings, "设置") {
                        go_settings = true;
                    }
                });
        });

        if go_details {
            self.page = Page::Details;
        }
        if go_settings {
            self.page = Page::Settings;
        }
        if click_action && self.busy.is_none() {
            if running {
                if ui
                    .alert_dialog("confirm-stop", "停止加速？")
                    .description("将恢复 hosts。")
                    .confirm("停止")
                    .danger()
                    .confirmed()
                {
                    self.busy = Some("stop");
                    self.send_action("stop");
                }
            } else {
                self.busy = Some("start");
                self.lease_active.store(true, Ordering::SeqCst);
                self.send_action("start");
            }
        }
    }

    fn ui_update_chip(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        let surface = if theme.is_dark() {
            Color::hex(0x242B3B).alpha(0.86)
        } else {
            Color::hex(0xFFFFFF).alpha(0.78)
        };
        let mut download = false;
        let mut launch = false;
        ui.row()
            .absolute()
            .left(20)
            .bottom(12)
            .items_center()
            .gap(8)
            .px(12)
            .py(6)
            .rounded(18)
            .bg(surface)
            .border(1.0, glass_border(&theme))
            .shadow(18, 5, glass_shadow(&theme))
            .children(|ui| match &self.update {
                UpdateUi::Ready(downloaded) => {
                    ui.text(format!("新版本 {} 已就绪", downloaded.version))
                        .text_sm();
                    if ui
                        .button("重启并更新")
                        .primary()
                        .small()
                        .disabled(self.busy.is_some())
                        .clicked()
                    {
                        launch = true;
                    }
                }
                UpdateUi::Available(item) => {
                    ui.text(format!("发现新版本 {}", item.version)).text_sm();
                    if ui.button("下载").primary().small().clicked() {
                        download = true;
                    }
                }
                UpdateUi::Downloading(item) => {
                    ui.text(format!("正在下载 {}…", item.version))
                        .text_sm()
                        .muted();
                }
                _ => {}
            });
        if download {
            self.trigger_download();
        }
        if launch {
            self.trigger_launch_update();
        }
    }

    fn has_update_banner(&self) -> bool {
        matches!(
            self.update,
            UpdateUi::Available(_) | UpdateUi::Downloading(_) | UpdateUi::Ready(_)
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
            UpdateUi::Downloading(item) => {
                let version = item.version.clone();
                ios_row(ui, |ui| {
                    ui.text(format!("正在下载 {version}…")).text_size(15.0);
                    ui.button("下载中…").outline().small().disabled(true);
                });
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
                self.toast = Some("网络设置已保存".to_string());
            }
        }
        if ipv6_changed {
            self.save_config(ui);
            self.toast = Some("网络设置已保存".to_string());
        }
    }

    fn ui_system_card(&mut self, ui: &mut Ui<'_>) {
        let mut autostart = self.config.autostart;
        let mut autostart_changed = false;
        ios_section(ui, "系统", |ui| {
            ios_row(ui, |ui| {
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
        if autostart_changed {
            self.config.autostart = autostart;
            let result = if autostart {
                ldodns_platform::autostart::enable(&self.config_path)
            } else {
                ldodns_platform::autostart::disable()
            };
            match result {
                Ok(()) => {
                    self.save_config(ui);
                    self.toast = Some(
                        if autostart {
                            "已开启开机自启动"
                        } else {
                            "已关闭开机自启动"
                        }
                        .to_string(),
                    );
                }
                Err(err) => {
                    // 计划任务创建/删除失败时回滚内存状态，避免开关仍显示为成功。
                    self.config.autostart = !autostart;
                    self.toast = Some(format!("设置开机自启动失败：{err:#}"));
                }
            }
        }
    }

    fn ui_tools_card(&mut self, ui: &mut Ui<'_>) {
        ios_section(ui, "维护", |ui| {
            if ios_action_row(ui, "恢复 hosts", false)
                && self.busy.is_none()
                && ui
                    .alert_dialog("confirm-restore-hosts", "恢复 hosts？")
                    .description("将覆盖当前 hosts。")
                    .confirm("恢复")
                    .danger()
                    .confirmed()
            {
                self.busy = Some("restore_hosts");
                self.send_action("restore_hosts");
            }
            ios_divider(ui);
            if ios_action_row(ui, "清理 hosts", false)
                && self.busy.is_none()
                && ui
                    .alert_dialog("confirm-clean-hosts", "清理 hosts？")
                    .description("仅移除 LDoDNS 管理的条目。")
                    .confirm("清理")
                    .danger()
                    .confirmed()
            {
                self.busy = Some("clean_hosts");
                self.send_action("clean_hosts");
            }
            ios_divider(ui);
            if ios_action_row(ui, "卸载根证书", false)
                && self.busy.is_none()
                && ui
                    .alert_dialog("confirm-uninstall-cert", "卸载根证书？")
                    .description("浏览器将不再信任本地证书。")
                    .confirm("卸载")
                    .danger()
                    .confirmed()
            {
                self.busy = Some("uninstall_cert");
                self.send_action("uninstall_cert");
            }
        });
        ios_section(ui, "危险操作", |ui| {
            if ios_action_row(ui, "清理环境", true)
                && self.busy.is_none()
                && ui
                    .alert_dialog("confirm-cleanup", "彻底恢复？")
                    .description("将停止加速并清理所有运行时数据。")
                    .confirm("彻底恢复")
                    .danger()
                    .confirmed()
            {
                self.busy = Some("cleanup");
                self.send_action("cleanup");
            }
        });
    }

    fn ui_update_card(&mut self, ui: &mut Ui<'_>) {
        let theme = ui.theme();
        ios_section(ui, "关于", |ui| {
            ios_row(ui, |ui| {
                ui.text("版本").text_size(15.0);
                ui.text(VERSION.trim())
                    .text_size(14.0)
                    .text_color(theme.muted_foreground);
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
                    self.toast = Some("当前构建未启用自动更新通道".to_string());
                } else if !ldodns_update::is_installed() {
                    self.toast = Some("仅安装版支持自动更新".to_string());
                } else {
                    self.trigger_check_update();
                }
            }
            if self.has_update_banner() {
                ios_divider(ui);
                self.ui_update_content(ui);
            }
            if let UpdateUi::Error(err) = &self.update {
                ios_divider(ui);
                ui.column().w_fill().px(16).py(12).children(|ui| {
                    ui.text(err).text_sm().text_color(theme.danger);
                });
            }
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
        // 通知统一从内容区右上角出现，避开自绘标题栏和窗口控制按钮。
        ui.set_toast_position(ToastPosition::TopRight);
        ui.set_toast_insets(Edges {
            top: 48.0,
            ..Edges::default()
        });
        // close_requested 返回 false 后 runner 不会调用 update，只在下一帧重绘，因此隐藏动作放在 ui 帧内。
        if self.pending_hide {
            self.pending_hide = false;
            ui.hide_window();
            return;
        }
        if let Some(text) = self.toast.take() {
            ui.toast(text);
        }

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
                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .children(|ui| {
                                    ui.row().gap(8).items_center().children(|ui| {
                                        brand_mark(ui);
                                        ui.text("LDoDNS").font_bold().text_size(15);
                                    });
                                    ui.row().gap(2).items_center().children(|ui| {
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
                    Page::Settings => self.ui_settings(ui),
                }
            });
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
            self.lease_active.store(false, Ordering::SeqCst);
            let _ = state::clear_ui_lease(&self.paths);
            app.quit();
            return;
        }
        if !self.started {
            self.started = true;
            let waker = app.waker();
            self.waker = Some(waker.clone());
            self._instance.wake_with(waker.clone());

            if let Ok(bitmap) = cpui::Bitmap::from_png(ICON_BYTES) {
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
            let icon = cpui::Bitmap::from_png(ICON_BYTES).ok();
            let mut options = Options::new("LDoDNS")
                .size(760.0, 560.0)
                .min_size(600.0, 460.0)
                .resizable(true)
                .decorations(false)
                .centered()
                .visible(!self.start_in_tray)
                .app_id(APP_ID);
            if let Some(icon) = icon {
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
                        let result = ldodns_update::check_latest().map_err(|e| format!("{e:#}"));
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
                    self.busy = Some("start");
                    self.lease_active.store(true, Ordering::SeqCst);
                    self.send_action("start");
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
                Event::Status(status) => self.status = status,
                Event::Logs(logs) => self.logs = logs,
                Event::UpdateChecked(result) => self.handle_update_checked(result),
                Event::UpdateDownloaded(result) => match result {
                    Ok(downloaded) => self.update = UpdateUi::Ready(downloaded),
                    Err(err) => {
                        self.update = UpdateUi::Error(err.clone());
                        self.toast = Some(format!("下载更新失败：{err}"));
                    }
                },
                Event::UpdateLaunch(result) => {
                    self.busy = None;
                    match result {
                        Ok(()) => self.quitting = true,
                        Err(err) => {
                            self.update = UpdateUi::Error(err.clone());
                            self.toast = Some(format!("启动更新失败：{err}"));
                        }
                    }
                }
                Event::ActionDone { action, result } => {
                    if self.busy == Some(action) {
                        self.busy = None;
                    }
                    match result {
                        Ok(()) => {
                            if action == "start" {
                                self.lease_active.store(true, Ordering::SeqCst);
                            } else if action == "stop" || action == "cleanup" {
                                self.lease_active.store(false, Ordering::SeqCst);
                                let _ = state::clear_ui_lease(&self.paths);
                            }
                            self.toast = Some(format!("{}完成", action_label(action)));
                        }
                        Err(err) => {
                            if action == "start" {
                                self.lease_active.store(false, Ordering::SeqCst);
                                let _ = state::clear_ui_lease(&self.paths);
                                // 托盘静默自启失败时不能把错误藏起来，恢复显示主窗口。
                                if self.start_in_tray {
                                    self.start_in_tray = false;
                                    app.show_window(Window::MAIN);
                                    app.focus_window(Window::MAIN);
                                }
                            }
                            self.toast = Some(format!("{}失败：{}", action_label(action), err))
                        }
                    }
                }
            }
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
    ui.row()
        .w_fill()
        .min_h(50.0)
        .items_center()
        .justify_between()
        .gap(12)
        .px(16)
        .py(9)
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
    let loading = busy.is_some();
    let label = if busy == Some("stop") {
        "正在停止"
    } else if loading {
        "正在启动"
    } else if running {
        "停止加速"
    } else {
        "开始加速"
    };
    let dark = ui.theme().is_dark();
    let response = ui
        .canvas(264.0, 264.0)
        .rounded(132.0)
        .aria_role(Role::Button)
        .aria_label(label)
        .paint(move |p| {
            let (w, h) = p.size();
            let (cx, cy) = (w / 2.0, h / 2.0);
            let response = p.response();
            let hovered = response.hovered() && !loading;
            let pressed = response.pressed() && !loading;
            let scale = if pressed {
                0.97
            } else if hovered {
                1.025
            } else {
                1.0
            };
            let r = 94.0 * scale;

            let (glow, c0, c1, c2, ink) = if running {
                if pressed {
                    (0x45D68D, 0xA8E8C8, 0x4CD698, 0x14965F, 0x083B26)
                } else if hovered {
                    (0x5FE0A1, 0xE4FFF0, 0x94F2C2, 0x2BC482, 0x083B26)
                } else {
                    (0x45D68D, 0xD8FFE9, 0x7CEBB5, 0x22B573, 0x0B4028)
                }
            } else if pressed {
                (0xFFB347, 0xFFE39A, 0xFFB347, 0xE2711F, 0x4A2506)
            } else if hovered {
                (0xFFC563, 0xFFF7CF, 0xFFD06B, 0xFF9838, 0x4A2506)
            } else {
                (0xFFB347, 0xFFF3B8, 0xFFC15A, 0xFF8A2B, 0x4A2506)
            };

            let halo = if dark { 0.24 } else { 0.30 };
            let halo_r = 128.0;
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

            let ink = Color::hex(ink);
            if !loading {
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

            let font = Font::ui(if loading { 20.0 } else { 23.0 }).bold();
            let text_w = p.measure(font, label);
            let text_y = if loading { cy - 12.0 } else { cy + 8.0 };
            p.text(font, (cx - text_w / 2.0, text_y), label, ink);
        });
    if response.hovered() && !loading {
        ui.set_cursor(CursorIcon::Pointer);
    }
    response.clicked() && !loading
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
    {
        ui.text(err).text_sm().text_color(theme.danger);
        return;
    }
    let (label, dot) = if let Some(kind) = busy {
        (
            if kind == "stop" {
                "正在停止…".to_string()
            } else {
                "正在启动…".to_string()
            },
            theme.muted_foreground,
        )
    } else if running {
        (
            pid.map(|value| format!("加速中 · PID {value}"))
                .unwrap_or_else(|| "加速中".to_string()),
            theme.success,
        )
    } else {
        ("未加速".to_string(), theme.muted_foreground.alpha(0.55))
    };
    ui.row().items_center().gap(7).children(|ui| {
        ui.canvas(7.0, 7.0).pointer_events_none().paint(move |p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), w / 2.0, dot);
        });
        ui.text(label).text_sm().text_color(theme.muted_foreground);
    });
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

fn brand_mark(ui: &mut Ui<'_>) {
    ui.canvas(18.0, 18.0).pointer_events_none().paint(|p| {
        let (w, h) = p.size();
        let stops = [
            ColorStop::new(Color::hex(0xFFF1A8), 0.0),
            ColorStop::new(Color::hex(0xFFB347), 0.55),
            ColorStop::new(Color::hex(0xFF7A2E), 1.0),
        ];
        p.fill_gradient(
            Rect::new(0.0, 0.0, w, h),
            w / 2.0,
            GradientShape::Radial,
            &stops,
        );
    });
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
    ldodns_update::cleanup_old_packages(&paths.update_dir, VERSION.trim());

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
    let app = LdodnsApp {
        paths,
        config_path,
        config,
        page: Page::Launcher,
        status,
        logs: Vec::new(),
        busy: None,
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
        update: UpdateUi::Idle,
        auto_start_pending: true,
        start_in_tray: from_autostart,
        toast: None,
        edge_draft,
    };

    let options = Options::new("LDoDNS")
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
