mod view;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use anyhow::{Context, Result, ensure};
use slint::{Model, VecModel};
use tempfile::NamedTempFile;

use crate::local::{self, CachedIso, Config, LocalHpm, LocalPaths};
use crate::online::{
    self, DownloadProgress, DownloadRequest, HpmCategory, HpmModule, LegacyHpmPartial, Notice,
    OnlineClient, PreparedUpdate, Release, Updates,
};
use crate::platform::{self, Drive, Inventory, Operation};
use crate::{AppWindow, UiNotification};

const CLIENT_BUILD: &str = "251209";
const CLIENT_VERSION: &str = "V0.4.251209";
const PAGE_HOME: &str = "Home";
const PAGE_HPM: &str = "HPMDl";
const NO_INSTALL_IMAGE: &str = "还未下载相关文件，请到首页下载。";
const NO_PE_INSTALL: &str = "还未安装HotPE或插入HotPEU盘。";
const ALL_PAGES: &[&str] = &[
    PAGE_HOME,
    "SetupToSys",
    "SetupToUDisk",
    "MakeISO",
    PAGE_HPM,
    "HPMMgr",
    "TaskMgr",
    "Docs",
    "Setting",
];

#[derive(Clone)]
enum Pending {
    Install(Operation, Option<String>),
    DownloadUpdate(UpdateKind, Release),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateKind {
    Image,
    Client,
}

#[derive(Clone)]
struct ModuleTransfer {
    queue_order: u64,
    module: HpmModule,
    drive: Drive,
    cancel: Arc<AtomicBool>,
    discard_on_cancel: bool,
    progress: Option<DownloadProgress>,
    error: Option<String>,
}

type StorageProbe = fn(&LocalPaths) -> Result<Inventory>;

enum Event {
    Inventory(Result<Inventory>),
    ImageCache(Result<Vec<CachedIso>>),
    Notice(Result<Notice>),
    Catalog(Result<Vec<HpmCategory>>),
    Updates(Result<Box<Updates>>, bool),
    InitialOnlineFinished,
    DocumentationOpened(Result<()>),
    Stage(i32, String),
    Finished(Operation, Result<()>),
    MainProgress(DownloadProgress),
    ImageDownloaded(Result<()>),
    IsoExported(Result<PathBuf>),
    UpdatePreparing,
    UpdatePrepared(Result<PreparedUpdate>),
    PeSettingsSaved(Result<Option<u32>>),
    ModuleProgress(String, DownloadProgress),
    ModuleFinished(String, Result<()>),
    ModulesChanged(Result<()>),
}

pub struct Controller {
    paths: LocalPaths,
    probe_storage: StorageProbe,
    open_docs: fn() -> Result<()>,
    config: Config,
    config_needs_repair: bool,
    fixture: bool,
    events: Sender<Event>,
    incoming: Receiver<Event>,
    inventory: Option<Inventory>,
    images: Vec<CachedIso>,
    modules: Vec<LocalHpm>,
    catalog: Vec<HpmCategory>,
    tasks: BTreeMap<String, ModuleTransfer>,
    next_task_order: u64,
    updates: Option<Updates>,
    pending: Option<Pending>,
    selected_usb: Option<String>,
    selected_pe: Option<String>,
    category: String,
    query: String,
    catalog_query: String,
    page: String,
    busy: Option<&'static str>,
    probing: bool,
    initial_cache_pending: bool,
    initial_online_pending: bool,
    initial_online_warning: bool,
    notifications: Rc<VecModel<UiNotification>>,
    next_notification_id: u64,
    wallpaper: Option<PathBuf>,
    log: Vec<String>,
    update_prompted: bool,
    closing: bool,
    help_query: String,
    help_topic: String,
    help_anchor_prefix: String,
    help_scroll_revision: i32,
}

impl Controller {
    pub fn new(root: PathBuf, fixture: bool) -> Result<Self> {
        let paths = LocalPaths::new(root);
        let (events, incoming) = mpsc::channel();
        let mut log = Vec::new();
        if !fixture && let Err(error) = paths.ensure_directories() {
            log.push(format!("初始化资源目录失败: {error:#}"));
        }
        let (config, config_needs_repair) = match Config::load(&paths.config) {
            Ok(config) => (config, false),
            Err(error) => {
                log.push(format!("读取客户端配置失败，已载入默认设置: {error:#}"));
                (Config::default(), true)
            }
        };
        Ok(Self {
            paths,
            probe_storage: platform::probe,
            open_docs: crate::docs_window::launch,
            config,
            config_needs_repair,
            fixture,
            events,
            incoming,
            inventory: None,
            images: Vec::new(),
            modules: Vec::new(),
            catalog: Vec::new(),
            tasks: BTreeMap::new(),
            next_task_order: 0,
            updates: None,
            pending: None,
            selected_usb: None,
            selected_pe: None,
            category: "0".into(),
            query: String::new(),
            catalog_query: String::new(),
            page: PAGE_HOME.into(),
            busy: None,
            probing: false,
            initial_cache_pending: false,
            initial_online_pending: false,
            initial_online_warning: false,
            notifications: Rc::new(VecModel::default()),
            next_notification_id: 0,
            wallpaper: None,
            log,
            update_prompted: false,
            closing: false,
            help_query: String::new(),
            help_topic: crate::help::HOME_TOPIC.into(),
            help_anchor_prefix: String::new(),
            help_scroll_revision: 0,
        })
    }

    pub fn start(&mut self, ui: &AppWindow) {
        ui.set_client_version(CLIENT_VERSION.into());
        ui.set_progress(-1.0);
        ui.set_flow_step(-1);
        ui.set_startup_text("检查环境".into());
        self.sync_settings(ui);
        self.sync_notice(ui);
        self.sync_page(ui);
        if self.fixture {
            self.fixture_catalog();
            ui.set_loading(false);
            self.sync_page(ui);
            return;
        }
        if self.config_needs_repair {
            self.notify(
                ui,
                "warning",
                "读取配置失败",
                "已载入默认设置。请在设置页检查原配置文件。",
            );
        }
        ui.set_loading(true);
        self.initial_cache_pending = true;
        self.initial_online_pending = true;
        self.scan_images();
        self.refresh(ui);
        self.fetch_online(false);
    }

    pub fn close(&mut self, ui: &AppWindow) -> bool {
        if self.busy.is_some() {
            self.notify(ui, "info", "", "请任务结束后再关闭");
            return false;
        }
        if self.has_active_module_downloads() {
            self.closing = true;
            for transfer in self.tasks.values().filter(|task| task.error.is_none()) {
                transfer.cancel.store(true, Ordering::Release);
            }
            self.notify(ui, "info", "", "正在结束下载任务…");
            return false;
        }
        if !self.fixture
            && !self.config_needs_repair
            && let Err(error) = self.config.save(&self.paths.config)
        {
            self.failed(ui, "保存设置失败", error);
            return false;
        }
        true
    }

    pub fn action(&mut self, ui: &AppWindow, action: &str, value: &str) {
        let result = self.dispatch(ui, action, value);
        if let Err(error) = result {
            self.failed(ui, "操作失败", error);
        }
    }

    fn dispatch(&mut self, ui: &AppWindow, action: &str, value: &str) -> Result<()> {
        match action {
            "close" => {
                if self.close(ui) {
                    slint::quit_event_loop()?;
                }
            }
            "navigate" => self.navigate(ui, value, None),
            "search" => {
                self.query = value.to_owned();
                if !value.is_empty() {
                    self.navigate(ui, PAGE_HPM, Some("search"));
                }
            }
            "query-changed" => self.query = value.to_owned(),
            "select-category" => {
                self.refresh_catalog_filter(Some(value));
                self.sync_page(ui);
            }
            "select-drive" => {
                ensure!(
                    value.is_empty() || self.drive(value).is_some_and(eligible_usb),
                    "目标 U 盘已变更，请重新选择"
                );
                self.selected_usb = (!value.is_empty()).then(|| value.to_owned());
                self.sync_page(ui);
            }
            "choose-pe-drive" => {
                if self
                    .inventory
                    .as_ref()
                    .is_some_and(|inventory| inventory.installations.iter().any(has_pe))
                {
                    ui.set_choose_pe_drive(true);
                } else {
                    self.not_ready(ui, NO_PE_INSTALL);
                }
            }
            "cancel-pe-drive-choice" => {
                ui.set_choose_pe_drive(false);
                self.maybe_offer_update(ui);
            }
            "select-pe-drive" => {
                ensure!(
                    self.pe_drive_for_choice(value).is_some(),
                    "所选 HotPE 安装已变更，请重新选择"
                );
                ui.set_choose_pe_drive(false);
                self.selected_pe = Some(value.to_owned());
                self.read_selected_pe(ui);
                self.sync_page(ui);
                self.maybe_offer_update(ui);
            }
            "refresh-disks" => self.refresh(ui),
            "download-pe" => {
                let release = self
                    .updates
                    .as_ref()
                    .and_then(|updates| updates.pe.clone())
                    .context("未获取到 HotPE 下载信息，请检查网络")?;
                self.download_release(ui, UpdateKind::Image, release)?;
            }
            "check-update" => self.fetch_online(true),
            "install-system" => self.install_prompt(ui, Operation::InstallSystem, None)?,
            "update-system" => self.install_prompt(ui, Operation::UpdateSystem, None)?,
            "uninstall-system" => self.install_prompt(ui, Operation::UninstallSystem, None)?,
            "install-usb" => self.install_prompt(ui, Operation::InstallUsb, Some(value))?,
            "update-usb" => self.install_prompt(ui, Operation::UpdateUsb, Some(value))?,
            "restore-usb" => self.install_prompt(ui, Operation::RestoreUsb, Some(value))?,
            "export-iso" => self.export_iso(ui)?,
            "pick-wallpaper" => {
                if let Some(file) = pick_wallpaper()? {
                    self.wallpaper = Some(file);
                    self.sync_wallpaper(ui);
                }
            }
            "save-wallpaper-preview" => {
                let source = self.wallpaper.as_deref().context("没有可保存的壁纸")?;
                if let Some(destination) = save_wallpaper_path(source)? {
                    local::export_wallpaper(source, &destination)?;
                    self.notify(ui, "success", "", "壁纸保存成功。");
                }
            }
            "save-pe-settings" => self.save_pe_settings(ui, value)?,
            "save-client-settings" => {
                let threads = value.parse::<u32>().context("下载线程数无效")?;
                ensure!([16, 32, 64, 128].contains(&threads), "下载线程数无效");
                self.config.settings.download_threads = threads;
                self.save_config()?;
                self.sync_settings(ui);
                self.notify(ui, "success", "", "设置保存成功!");
            }
            "set-theme" | "select-theme" if matches!(value, "dark" | "light" | "auto") => {
                self.config.settings.theme_mode = value.to_owned();
                self.save_config()?;
                self.sync_settings(ui);
            }
            "hpm-action" => self.hpm_action(ui, value)?,
            "hpm-aux" => self.hpm_aux(ui, value)?,
            "confirm" => {
                let pending = self.pending.take();
                ui.set_dialog_title("".into());
                ui.set_dialog_text("".into());
                ui.set_dialog_details(Default::default());
                ui.set_dialog_notes(Default::default());
                if value == "yes"
                    && let Some(pending) = pending
                {
                    self.confirm(ui, pending)?;
                } else {
                    self.maybe_offer_update(ui);
                }
            }
            "help-search" => {
                self.help_query = value.to_owned();
                self.sync_rows(ui);
            }
            "help-open" => {
                if let Some((topic, fragment)) = crate::help::search_result_target(value) {
                    self.set_help_location(topic, Some(&fragment));
                    self.sync_rows(ui);
                } else if crate::help::body(value).is_some() {
                    self.set_help_location(value, None);
                    self.sync_rows(ui);
                }
            }
            "help-link" => {
                self.open_help_link(ui, value)?;
            }
            "dismiss-notice" => {
                self.config.notice.show = false;
                self.sync_notice(ui);
                if !self.config_needs_repair {
                    self.save_config()?;
                }
            }
            "dismiss-notification" => self.dismiss_notification(ui, value),
            "show-log" => self.dialog(ui, "运行日志", &self.log.join("\n"), None),
            "self-test" => {
                let message = format!(
                    "客户端目录：{}\n工具目录：{}\n已发现 {} 个 HotPE 镜像",
                    self.paths.root.display(),
                    self.paths.tools.display(),
                    self.images.len()
                );
                self.dialog(ui, "测试", &message, None);
            }
            "edit-config" if !self.fixture => {
                if !self.paths.config.is_file() {
                    self.save_config()?;
                }
                #[cfg(windows)]
                std::process::Command::new("notepad.exe")
                    .arg(&self.paths.config)
                    .spawn()?;
                #[cfg(not(windows))]
                open::that_detached(&self.paths.config)?;
            }
            "open-link" if !self.fixture => {
                let url = reqwest::Url::parse(value).context("链接地址无效")?;
                ensure!(matches!(url.scheme(), "https" | "http"), "链接协议无效");
                open::that_detached(url.as_str()).context("无法打开链接")?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn tick(&mut self, ui: &AppWindow) {
        while let Ok(event) = self.incoming.try_recv() {
            self.event(ui, event);
        }
    }

    fn event(&mut self, ui: &AppWindow, event: Event) {
        match event {
            Event::Inventory(result) => {
                self.probing = false;
                ui.set_locked(self.busy.is_some());
                match result {
                    Ok(inventory) => self.inventory = Some(inventory),
                    Err(error) => {
                        self.inventory = None;
                        ui.set_choose_pe_drive(false);
                        self.failed(ui, "刷新磁盘失败", error);
                    }
                }
                self.select_default_drives();
                if self.selected_pe.is_none() {
                    ui.set_choose_pe_drive(false);
                }
                self.read_selected_pe(ui);
                self.sync_page(ui);
                self.finish_initial_scan(ui);
                self.maybe_offer_update(ui);
            }
            Event::ImageCache(result) => {
                self.initial_cache_pending = false;
                match result {
                    Ok(images) => self.images = images,
                    Err(error) => self.failed(ui, "读取本地镜像失败", error),
                }
                self.sync_page(ui);
                self.finish_initial_scan(ui);
                self.maybe_offer_update(ui);
            }
            Event::Notice(Ok(notice)) => {
                let remembered = &mut self.config.notice;
                if remembered.content != notice.content {
                    remembered.show = !notice.content.is_empty();
                    remembered.content = notice.content;
                    remembered.kind = notice.kind;
                }
                self.sync_notice(ui);
            }
            Event::Catalog(Ok(catalog)) => {
                self.catalog = catalog;
                self.sync_page(ui);
            }
            Event::Updates(Ok(updates), requested) => {
                self.updates = Some(*updates);
                if requested {
                    self.update_prompted = false;
                    if self.available_update().is_none() {
                        self.notify(ui, "info", "", "当前已是最新版本");
                    }
                }
                self.sync_page(ui);
                self.maybe_offer_update(ui);
            }
            Event::Updates(Err(error), true) => self.failed(ui, "检查更新失败", error),
            Event::Updates(Err(error), false) => {
                self.record(format!("检查更新: {error:#}"));
                if error
                    .chain()
                    .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
                    .any(|cause| cause.is_connect() || cause.is_timeout())
                {
                    if ui.get_loading() {
                        self.initial_online_warning = true;
                    } else {
                        self.notify(ui, "warning", "在线服务暂不可用", "可以继续使用本地功能。");
                    }
                }
            }
            Event::InitialOnlineFinished => {
                self.initial_online_pending = false;
                self.finish_initial_scan(ui);
                self.maybe_offer_update(ui);
            }
            Event::Notice(Err(error)) | Event::Catalog(Err(error)) => {
                self.record(format!("在线数据: {error:#}"));
            }
            Event::DocumentationOpened(result) => {
                if let Err(error) = result {
                    self.failed(ui, "无法打开文档", error);
                }
            }
            Event::Stage(step, message) => {
                ui.set_flow_step(step);
                ui.set_flow_message(message.into());
            }
            Event::Finished(operation, result) => {
                self.finish(ui);
                let feedback = operation_feedback(operation);
                match result {
                    Ok(()) => {
                        let message = if operation == Operation::InstallSystem {
                            let seconds = Config::load(&self.paths.config)
                                .unwrap_or_default()
                                .settings
                                .boot_wait_seconds;
                            format!("每次重启都有{seconds}S的等待时间。")
                        } else {
                            feedback.success_body.to_owned()
                        };
                        self.notify_for(
                            ui,
                            "success",
                            feedback.success_title,
                            &message,
                            feedback.duration,
                        );
                    }
                    Err(error) => {
                        if feedback.failure_help.is_empty() {
                            self.failed(ui, feedback.failure_title, error);
                        } else {
                            self.record(format!("{}: {error:#}", feedback.failure_title));
                            let message = format!("{}\n{error:#}", feedback.failure_help);
                            self.notify_for(
                                ui,
                                "error",
                                feedback.failure_title,
                                &message,
                                feedback.duration,
                            );
                        }
                    }
                }
                self.refresh(ui);
            }
            Event::MainProgress(progress) => {
                ui.set_progress(f32::from(progress.percentage));
                let label = transfer_label(&progress);
                ui.set_status_text(label.into());
            }
            Event::ImageDownloaded(result) => {
                self.finish(ui);
                match result {
                    Ok(()) => {
                        self.notify(ui, "success", "下载完成", "文件下载完成可以继续操作。");
                        self.maybe_offer_update(ui);
                    }
                    Err(error) => self.failed(ui, "下载失败", error),
                }
            }
            Event::IsoExported(result) => {
                self.finish(ui);
                match result {
                    Ok(path) => self.notify_for(
                        ui,
                        "success",
                        "镜像生成成功！",
                        &format!("已保存到:{}", path.display()),
                        10,
                    ),
                    Err(error) => {
                        self.record(format!("镜像生成失败！: {error:#}"));
                        self.notify_for(
                            ui,
                            "error",
                            "镜像生成失败！",
                            &format!("请前往官网下载或重试。\n{error:#}"),
                            10,
                        );
                    }
                }
            }
            Event::UpdatePreparing => {
                ui.set_progress(100.0);
                ui.set_status_text("正在部署更新，请等待软件重启".into());
            }
            Event::UpdatePrepared(result) => {
                self.finish(ui);
                match result.and_then(|update| {
                    self.save_config()?;
                    update.launch(&self.paths.root, std::process::id())
                }) {
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => self.failed(ui, "客户端更新失败", error),
                }
            }
            Event::PeSettingsSaved(result) => {
                self.finish(ui);
                match result.and_then(|seconds| {
                    if let Some(seconds) = seconds {
                        self.config.settings.boot_wait_seconds = seconds;
                    }
                    self.save_config()
                }) {
                    Ok(()) => {
                        self.read_selected_pe(ui);
                        self.sync_settings(ui);
                        self.notify(ui, "success", "", "设置保存成功!");
                    }
                    Err(error) => self.failed(ui, "保存设置失败", error),
                }
            }
            Event::ModuleProgress(id, progress) => {
                if let Some(task) = self.tasks.get_mut(&id)
                    && !task.cancel.load(Ordering::Acquire)
                {
                    task.progress = Some(progress);
                    self.sync_rows(ui);
                }
            }
            Event::ModuleFinished(id, result) => {
                let task = self.tasks.get(&id);
                let cancelled = task.is_some_and(|task| task.cancel.load(Ordering::Acquire));
                let discard = task.is_some_and(|task| task.discard_on_cancel);
                match result {
                    Ok(()) => {
                        if let Some(task) = self.tasks.remove(&id) {
                            self.notify(
                                ui,
                                "success",
                                "",
                                &format!("模块安装成功：{}", task.module.name),
                            );
                        }
                    }
                    Err(_) if cancelled && !discard => {
                        self.tasks.remove(&id);
                    }
                    Err(_) if cancelled => match self.discard_module_partial(&id) {
                        Ok(()) => {
                            self.tasks.remove(&id);
                        }
                        Err(error) => {
                            if let Some(task) = self.tasks.get_mut(&id) {
                                task.error = Some(format!("{error:#}"));
                            }
                            self.closing = false;
                            self.failed(ui, "取消下载失败", error);
                        }
                    },
                    Err(error) => {
                        let message = format!("{error:#}");
                        if let Some(task) = self.tasks.get_mut(&id) {
                            task.error = Some(message.clone());
                        }
                        self.failed(ui, "下载错误！", error);
                    }
                }
                self.read_selected_modules();
                self.sync_page(ui);
                if self.closing && !self.has_active_module_downloads() {
                    self.closing = false;
                    if self.close(ui) {
                        let _ = slint::quit_event_loop();
                    }
                } else {
                    self.maybe_offer_update(ui);
                }
            }
            Event::ModulesChanged(result) => {
                self.finish(ui);
                self.read_selected_modules();
                self.sync_page(ui);
                if let Err(error) = result {
                    self.failed(ui, "操作模块失败", error);
                }
            }
        }
    }

    fn finish_initial_scan(&mut self, ui: &AppWindow) {
        if !ui.get_loading() || self.probing || self.initial_cache_pending {
            return;
        }
        ui.set_startup_text("检查更新".into());
        if self.initial_online_pending {
            return;
        }
        ui.set_loading(false);
        if self
            .inventory
            .as_ref()
            .is_some_and(|inventory| inventory.installations.len() > 1)
        {
            ui.set_choose_pe_drive(true);
        }
        let online_warning = std::mem::take(&mut self.initial_online_warning);
        let mark = self.paths.root.join("update.mark");
        if !self.fixture && mark.is_file() && std::fs::remove_file(mark).is_ok() {
            let message = if online_warning {
                "客户端已经成功更新到最新版本！\n在线服务暂不可用，可以继续使用本地功能。"
            } else {
                "客户端已经成功更新到最新版本！"
            };
            self.notify_for(ui, "success", "更新完成", message, 30);
        } else if online_warning {
            self.notify(ui, "warning", "在线服务暂不可用", "可以继续使用本地功能。");
        }
    }

    fn navigate(&mut self, ui: &AppWindow, page: &str, catalog_category: Option<&str>) {
        if !ALL_PAGES.contains(&page) {
            return;
        }
        if self.busy.is_some() || self.probing && !ui.get_loading() {
            self.notify(ui, "info", "", "请任务结束后再切换页面");
        } else if page == "Docs" && !self.fixture {
            let open_docs = self.open_docs;
            self.spawn(move |sender| {
                let _ = sender.send(Event::DocumentationOpened(open_docs()));
            });
        } else if page == PAGE_HPM && self.catalog.is_empty() {
            self.notify(ui, "warning", "", "未获取到模块列表，功能不可用。");
        } else {
            if page == PAGE_HPM && (page != self.page || catalog_category.is_some()) {
                self.refresh_catalog_filter(catalog_category);
            }
            if page != self.page && (page == "Docs" || self.page == "Docs") {
                self.set_help_location(crate::help::HOME_TOPIC, None);
            }
            self.page = page.to_owned();
            self.sync_page(ui);
            if page == PAGE_HOME {
                self.maybe_offer_update(ui);
            }
        }
    }

    fn refresh_catalog_filter(&mut self, category: Option<&str>) {
        self.catalog_query.clone_from(&self.query);
        if let Some(category) = category {
            self.category = category.to_owned();
        }
        if self.catalog_query.is_empty() && self.category == "search" {
            self.category = "0".into();
        }
    }

    fn refresh(&mut self, ui: &AppWindow) {
        if self.fixture || self.probing || self.busy.is_some() {
            return;
        }
        self.probing = true;
        ui.set_locked(true);
        let paths = self.paths.clone();
        let probe_storage = self.probe_storage;
        self.spawn(move |sender| {
            let _ = sender.send(Event::Inventory(probe_storage(&paths)));
        });
    }

    fn scan_images(&self) {
        let cache = self.paths.pe_cache.clone();
        self.spawn(move |sender| {
            let _ = sender.send(Event::ImageCache(local::scan_iso_cache(&cache)));
        });
    }

    fn fetch_online(&self, requested: bool) {
        if self.fixture {
            return;
        }
        let base = self.config.settings.api_base.clone();
        self.spawn(move |sender| {
            match OnlineClient::new(&base) {
                Ok(client) => std::thread::scope(|scope| {
                    scope.spawn(|| {
                        let _ = sender.send(Event::Notice(client.notice()));
                    });
                    scope.spawn(|| {
                        let _ = sender.send(Event::Catalog(client.hpm_catalog()));
                    });
                    let _ = sender.send(Event::Updates(client.updates().map(Box::new), requested));
                }),
                Err(error) => {
                    let _ = sender.send(Event::Updates(Err(error), requested));
                }
            }
            if !requested {
                let _ = sender.send(Event::InitialOnlineFinished);
            }
        });
    }

    fn spawn(&self, start: impl FnOnce(Sender<Event>) + Send + 'static) {
        let sender = self.events.clone();
        std::thread::spawn(move || start(sender));
    }

    fn begin(&mut self, ui: &AppWindow, job: &'static str) -> Result<()> {
        ensure!(!self.fixture, "预览数据仅用于界面对照");
        ensure!(!self.closing, "正在结束下载任务…");
        ensure!(
            self.busy.is_none() && !self.probing,
            "请任务结束后再执行操作"
        );
        self.busy = Some(job);
        ui.set_locked(true);
        Ok(())
    }

    fn finish(&mut self, ui: &AppWindow) {
        self.busy = None;
        ui.set_locked(self.probing);
        ui.set_flow_step(-1);
        ui.set_flow_message("".into());
        ui.set_progress(-1.0);
        ui.set_status_text("".into());
    }

    fn available_update(&self) -> Option<(UpdateKind, Release)> {
        let updates = self.updates.as_ref()?;
        if let Some(release) = &updates.client
            && newer_than(&release.id, CLIENT_BUILD)
        {
            return Some((UpdateKind::Client, release.clone()));
        }
        if let Some(image) = self.images.first()
            && let Some(release) = &updates.pe
            && newer_than(&release.id, &image.release_id.to_string())
        {
            return Some((UpdateKind::Image, release.clone()));
        }
        None
    }

    fn maybe_offer_update(&mut self, ui: &AppWindow) {
        if self.update_prompted
            || ui.get_loading()
            || self.page != PAGE_HOME
            || self.pending.is_some()
            || !ui.get_dialog_title().is_empty()
            || ui.get_choose_pe_drive()
            || self.busy.is_some()
            || self.probing
            || self.closing
        {
            return;
        }
        if let Some((kind, release)) = self.available_update() {
            if kind == UpdateKind::Client && self.has_active_module_downloads() {
                return;
            }
            self.update_prompted = true;
            let title = match kind {
                UpdateKind::Image => "🎉PE资源有新版本发布，是否更新？",
                UpdateKind::Client => "🎉客户端有新版本发布，是否更新？",
            };
            let size = release
                .size
                .map(view::format_size)
                .unwrap_or_else(|| "—".into());
            let version = format!("{} (id{})", release.name, release.id);
            let details = [
                ("更新版本", version),
                ("更新日志", release.body.clone()),
                ("发布日期", release.push_time.clone()),
                ("更新大小", size),
            ];
            let notes = crate::help::normalize_markdown(&release.body);
            let notes = slint::StyledText::from_markdown(&notes)
                .unwrap_or_else(|_| slint::StyledText::from_plain_text(&release.body));
            self.dialog(ui, title, "", Some(Pending::DownloadUpdate(kind, release)));
            ui.set_dialog_details(view::model(details.map(|(id, label)| crate::UiOption {
                id: id.into(),
                label: label.into(),
            })));
            ui.set_dialog_notes(notes);
        }
    }

    fn download_release(
        &mut self,
        ui: &AppWindow,
        kind: UpdateKind,
        release: Release,
    ) -> Result<()> {
        let file = portable_file_name(&release.file_name)?;
        let destination = match kind {
            UpdateKind::Image => self.paths.pe_cache.join(file),
            UpdateKind::Client => client_update_destination(&self.paths.client_cache, &release)?,
        };
        let expected_extension = if kind == UpdateKind::Image {
            "iso"
        } else {
            "7z"
        };
        ensure!(
            Path::new(file)
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case(expected_extension)),
            "更新资源的文件格式不匹配"
        );
        if kind == UpdateKind::Client {
            ensure!(
                !self.has_active_module_downloads(),
                "请先完成或取消模块下载任务再更新客户端"
            );
            ensure!(cfg!(windows), "请在 Windows 便携版中更新客户端");
            validate_client_update_root(&std::env::current_exe()?, &self.paths.root)?;
        }
        let mut urls = [release.download_url, release.download_url_github]
            .into_iter()
            .filter(|url| !url.is_empty())
            .collect::<Vec<_>>();
        if kind == UpdateKind::Client {
            ensure!(
                reqwest::Url::parse(&self.config.settings.api_base)?.scheme() == "https",
                "客户端更新需要使用 HTTPS 更新源"
            );
            urls.retain(|url| reqwest::Url::parse(url).is_ok_and(|url| url.scheme() == "https"));
        }
        ensure!(!urls.is_empty(), "未获取到可用下载地址");
        let request = DownloadRequest {
            urls,
            destination,
            threads: self.download_threads(),
            expected_size: release.size,
            sha256: release.sha256,
        };
        self.begin(ui, "下载")?;
        ui.set_progress(0.0);
        ui.set_status_text("请求中...".into());
        let paths = self.paths.clone();
        let api_base = self.config.settings.api_base.clone();
        self.spawn(move |sender| {
            let cancel = AtomicBool::new(false);
            let progress = |progress| {
                let _ = sender.send(Event::MainProgress(progress));
            };
            let aria2 = paths.tools.join("aria2c.exe");
            let result = if kind == UpdateKind::Client {
                online::download_client(&aria2, &paths.root, &request, &cancel, progress)
            } else {
                online::download(&aria2, &request, &cancel, progress)
            };
            let event = match kind {
                UpdateKind::Image => Event::ImageDownloaded(result.map(|_| {
                    let images = local::scan_iso_cache(&paths.pe_cache);
                    let updates = OnlineClient::new(&api_base)
                        .and_then(|client| client.updates())
                        .map(Box::new);
                    let _ = sender.send(Event::ImageCache(images));
                    let _ = sender.send(Event::Updates(updates, false));
                })),
                UpdateKind::Client => Event::UpdatePrepared(result.and_then(|file| {
                    let _ = sender.send(Event::UpdatePreparing);
                    online::prepare_update(&paths.root, &paths.tools.join("7z/7z.exe"), &file)
                })),
            };
            let _ = sender.send(event);
        });
        Ok(())
    }

    fn install_prompt(
        &mut self,
        ui: &AppWindow,
        operation: Operation,
        usb_selection: Option<&str>,
    ) -> Result<()> {
        ensure!(
            !self.probing && self.busy.is_none(),
            "请任务结束后再执行操作"
        );
        let selected = if is_usb_operation(&operation) {
            Some(self.require_selected_usb(usb_selection)?)
        } else {
            None
        };
        let drive = selected.map(|drive| drive.id.clone());
        if requires_image(&operation) && self.images.is_empty() {
            self.not_ready(ui, NO_INSTALL_IMAGE);
            return Ok(());
        }
        if matches!(operation, Operation::InstallUsb | Operation::RestoreUsb) {
            let (title, message) = operation_prompt(&operation);
            let selected = selected.context("请插入并选择 U 盘")?;
            let body = format!("{message}\n{}", view::usb_drive_label(selected));
            self.dialog(ui, title, &body, Some(Pending::Install(operation, drive)));
            Ok(())
        } else {
            self.run_install(ui, operation, drive)
        }
    }

    fn confirm(&mut self, ui: &AppWindow, pending: Pending) -> Result<()> {
        match pending {
            Pending::Install(action, drive) => self.run_install(ui, action, drive),
            Pending::DownloadUpdate(kind, release) => self.download_release(ui, kind, release),
        }
    }

    fn run_install(
        &mut self,
        ui: &AppWindow,
        action: Operation,
        drive: Option<String>,
    ) -> Result<()> {
        if is_usb_operation(&action) {
            let selected = self.require_selected_usb(drive.as_deref())?;
            ensure!(
                !self
                    .tasks
                    .values()
                    .any(|task| task.error.is_none() && task.drive.same_physical_disk(selected)),
                "请先完成或取消此 U 盘的下载任务"
            );
        } else {
            ensure!(
                !self
                    .tasks
                    .values()
                    .any(|task| task.drive.is_system && task.error.is_none()),
                "请先完成或取消系统盘的下载任务"
            );
        }
        let image = self.images.first().map(|image| image.path.clone());
        if requires_image(&action) && image.is_none() {
            self.not_ready(ui, NO_INSTALL_IMAGE);
            return Ok(());
        }
        let initial_step = if matches!(&action, Operation::RestoreUsb | Operation::UninstallSystem)
        {
            -2
        } else {
            0
        };
        self.begin(ui, "安装任务")?;
        ui.set_flow_step(initial_step);
        ui.set_flow_message("准备中…".into());
        let paths = self.paths.clone();
        self.spawn(move |sender| {
            let result = platform::perform(
                &paths,
                action,
                drive.as_deref(),
                image.as_deref(),
                |step, text| {
                    let _ = sender.send(Event::Stage(step, text.to_owned()));
                },
            );
            let _ = sender.send(Event::Finished(action, result));
        });
        Ok(())
    }

    fn export_iso(&mut self, ui: &AppWindow) -> Result<()> {
        let Some(image) = self.images.first() else {
            self.not_ready(ui, NO_INSTALL_IMAGE);
            return Ok(());
        };
        let Some(destination) = save_iso_path(&image.file_name)? else {
            return Ok(());
        };
        let image = image.path.clone();
        self.begin(ui, "生成镜像")?;
        ui.set_flow_step(0);
        ui.set_flow_message("正在生成镜像".into());
        self.spawn(move |sender| {
            let result = local::export_iso(&image, &destination).map(|()| destination);
            let _ = sender.send(Event::IsoExported(result));
        });
        Ok(())
    }

    fn save_pe_settings(&mut self, ui: &AppWindow, value: &str) -> Result<()> {
        let Some(drive) = self.pe_drive().cloned() else {
            self.not_ready(ui, NO_PE_INSTALL);
            return Ok(());
        };
        ensure!(!self.config_needs_repair, "请先修复客户端配置文件");
        let boot_wait = if self.selected_pe_is_system_installation() {
            let value = value.parse::<u32>().context("启动等待时间无效")?;
            ensure!((3..=600).contains(&value), "启动等待时间应为 3 到 600 秒");
            Some(value)
        } else {
            None
        };
        let wallpaper = self.wallpaper.clone();
        self.begin(ui, "保存设置")?;
        let paths = self.paths.clone();
        let probe_storage = self.probe_storage;
        self.spawn(move |sender| {
            let result = (|| {
                let root = current_pe_root(&paths, &drive, probe_storage)?;
                if let Some(source) = &wallpaper
                    && local::wallpaper_path(&root).as_ref() != Some(source)
                {
                    local::save_wallpaper(&root, source)?;
                }
                if let Some(value) = boot_wait {
                    platform::perform(
                        &paths,
                        Operation::SetBootWait(value as u16),
                        None,
                        None,
                        |_, _| {},
                    )?;
                }
                Ok(boot_wait)
            })();
            let _ = sender.send(Event::PeSettingsSaved(result));
        });
        Ok(())
    }

    fn hpm_action(&mut self, ui: &AppWindow, value: &str) -> Result<()> {
        match self.page.as_str() {
            PAGE_HPM => {
                let module = self
                    .catalog
                    .iter()
                    .flat_map(|category| &category.modules)
                    .find(|module| module.file_name == value)
                    .cloned()
                    .context("未找到模块")?;
                let Some(drive) = self.pe_drive().cloned() else {
                    self.not_ready(ui, NO_PE_INSTALL);
                    return Ok(());
                };
                self.start_module(ui, module, drive)?;
            }
            "HPMMgr" => {
                let module = self
                    .modules
                    .iter()
                    .find(|module| module.file_name == value)
                    .context("未找到本地模块")?;
                let file_name = module.file_name.clone();
                let legacy = module.legacy;
                let enabled = !module.enabled;
                self.modify_hpm(ui, move |root| {
                    local::set_hpm_enabled(root, &file_name, legacy, enabled)
                })?;
            }
            "TaskMgr" => {
                if let Some(task) = self
                    .tasks
                    .get(value)
                    .filter(|task| task.error.is_some())
                    .cloned()
                {
                    self.start_module(ui, task.module, task.drive)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn hpm_aux(&mut self, ui: &AppWindow, value: &str) -> Result<()> {
        match self.page.as_str() {
            "HPMMgr" => {
                let module = self
                    .modules
                    .iter()
                    .find(|module| module.file_name == value)
                    .context("未找到本地模块")?;
                let file_name = module.file_name.clone();
                let legacy = module.legacy;
                self.modify_hpm(ui, move |root| local::delete_hpm(root, &file_name, legacy))?;
            }
            "TaskMgr" => {
                if let Some(task) = self.tasks.get_mut(value) {
                    if task.error.is_some() {
                        self.discard_module_partial(value)?;
                        self.tasks.remove(value);
                    } else {
                        task.discard_on_cancel = true;
                        task.cancel.store(true, Ordering::Release);
                    }
                }
                self.sync_page(ui);
            }
            _ => {}
        }
        Ok(())
    }

    fn discard_module_partial(&self, task_id: &str) -> Result<()> {
        let destination = module_cache_destination(&self.paths, task_id);
        online::discard_hpm_partial(&self.paths.root, &destination)
            .context("无法清理模块下载暂存文件")
    }

    fn start_module(&mut self, ui: &AppWindow, module: HpmModule, drive: Drive) -> Result<()> {
        ensure!(!self.fixture, "预览数据仅用于界面对照");
        ensure!(!self.closing, "正在结束下载任务…");
        ensure!(
            drive.identity_verified || drive.is_system,
            "无法确认目标 HotPE 盘身份"
        );
        let root = pe_mount(&drive).context("HotPE 盘没有可用路径")?;
        let target_file = local::hpm_download_path(root, &module.file_name)?;
        ensure!(
            self.busy.is_none() && !self.probing,
            "请任务结束后再执行操作"
        );
        portable_file_name(&module.file_name)?;
        let task_id = module_key(&drive, &module.file_name);
        if self
            .tasks
            .get(&task_id)
            .is_some_and(|task| task.error.is_none())
        {
            return Ok(());
        }
        let destination = module_cache_destination(&self.paths, &task_id);
        std::fs::create_dir_all(destination.parent().context("下载暂存目录无效")?)?;
        let request = DownloadRequest {
            urls: vec![module.download_url.clone()],
            destination,
            threads: self.download_threads(),
            expected_size: module.size,
            sha256: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.tasks.insert(
            task_id.clone(),
            ModuleTransfer {
                queue_order: self.next_task_order,
                module,
                drive: drive.clone(),
                cancel: Arc::clone(&cancel),
                discard_on_cancel: false,
                progress: None,
                error: None,
            },
        );
        self.next_task_order += 1;
        self.sync_page(ui);
        let paths = self.paths.clone();
        let probe_storage = self.probe_storage;
        self.spawn(move |sender| {
            let result = (|| {
                let read_root = || current_pe_root(&paths, &drive, probe_storage);
                let root = read_root()?;
                let name = target_file
                    .file_name()
                    .and_then(|part| part.to_str())
                    .context("模块文件名无效")?;
                ensure!(
                    local::hpm_download_path(&root, name)? == target_file,
                    "目标模块路径已变更"
                );
                let legacy = online::seed_legacy_hpm_partial(&target_file, &request, &cancel)?;
                let file = online::download_hpm(
                    &paths.tools.join("aria2c.exe"),
                    &request,
                    &cancel,
                    |progress| {
                        let _ = sender.send(Event::ModuleProgress(task_id.clone(), progress));
                    },
                )?;
                publish_module(&file, &target_file, &cancel, legacy.as_ref(), read_root)
            })();
            let _ = sender.send(Event::ModuleFinished(task_id, result));
        });
        Ok(())
    }

    fn selected_usb(&self) -> Option<&Drive> {
        self.drive(self.selected_usb.as_deref()?)
            .filter(|drive| eligible_usb(drive))
    }

    fn require_selected_usb(&self, emitted_id: Option<&str>) -> Result<&Drive> {
        let id = emitted_id
            .filter(|id| !id.is_empty())
            .context("请插入并选择 U 盘")?;
        let selected = self
            .selected_usb()
            .filter(|drive| drive.id == id)
            .context("目标 U 盘已变更，请重新选择")?;
        if let Some(reason) = usb_write_restriction(selected) {
            anyhow::bail!("{reason}");
        }
        Ok(selected)
    }

    fn pe_drive(&self) -> Option<&Drive> {
        self.pe_drive_for_choice(self.selected_pe.as_deref()?)
    }

    fn pe_drive_for_choice(&self, choice: &str) -> Option<&Drive> {
        self.inventory
            .as_ref()?
            .installations
            .iter()
            .find(|drive| has_pe(drive) && pe_choice_id(drive) == choice)
    }

    fn selected_pe_is_system_installation(&self) -> bool {
        self.inventory
            .as_ref()
            .and_then(Inventory::system_drive)
            .is_some_and(|system| {
                self.selected_pe.as_deref() == Some(pe_choice_id(system).as_str())
            })
    }

    fn drive(&self, id: &str) -> Option<&Drive> {
        self.inventory
            .as_ref()?
            .drives
            .iter()
            .find(|drive| drive.id == id)
    }

    fn pe_root(&self) -> Result<&Path> {
        self.pe_drive()
            .and_then(pe_mount)
            .context("还未安装HotPE或插入HotPEU盘。")
    }

    fn has_active_module_downloads(&self) -> bool {
        self.tasks.values().any(|task| task.error.is_none())
    }

    fn modify_hpm(
        &mut self,
        ui: &AppWindow,
        mutation: impl FnOnce(&Path) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let drive = self
            .pe_drive()
            .context("还未安装HotPE或插入HotPEU盘。")?
            .clone();
        self.begin(ui, "管理模块")?;
        let paths = self.paths.clone();
        let probe_storage = self.probe_storage;
        self.spawn(move |sender| {
            let result =
                current_pe_root(&paths, &drive, probe_storage).and_then(|root| mutation(&root));
            let _ = sender.send(Event::ModulesChanged(result));
        });
        Ok(())
    }

    fn select_default_drives(&mut self) {
        let Some(inventory) = &self.inventory else {
            self.selected_usb = None;
            self.selected_pe = None;
            return;
        };
        if self.selected_usb().is_none() {
            self.selected_usb = inventory
                .drives
                .iter()
                .find(|drive| eligible_usb(drive))
                .map(|drive| drive.id.clone());
        }
        if self.pe_drive().is_none() {
            self.selected_pe = inventory
                .installations
                .iter()
                .rev()
                .find(|drive| has_pe(drive))
                .map(pe_choice_id);
        }
    }

    fn read_selected_modules(&mut self) {
        self.modules = self
            .pe_root()
            .ok()
            .and_then(|root| local::list_hpm(root).ok())
            .unwrap_or_default();
    }

    fn read_selected_pe(&mut self, ui: &AppWindow) {
        self.read_selected_modules();
        self.wallpaper = self.pe_root().ok().and_then(local::wallpaper_path);
        self.sync_wallpaper(ui);
    }

    fn set_help_location(&mut self, topic: &str, fragment: Option<&str>) {
        self.help_query.clear();
        self.help_topic = topic.to_owned();
        self.help_anchor_prefix = fragment
            .and_then(|id| crate::help::anchor_prefix(topic, id))
            .unwrap_or_default();
        self.help_scroll_revision = self.help_scroll_revision.wrapping_add(1);
    }

    fn open_help_link(&mut self, ui: &AppWindow, reference: &str) -> Result<()> {
        let base = reqwest::Url::parse(crate::docs_window::DOCS_URL)?
            .join(&format!("{}.html", self.help_topic))?;
        let link = base.join(reference).context("文档链接无效")?;
        let internal_id = link
            .path()
            .trim_start_matches('/')
            .trim_end_matches(".html")
            .trim_end_matches(".md");
        let internal_id = if internal_id.is_empty() {
            crate::help::HOME_TOPIC
        } else {
            internal_id
        };
        let fragment = link.fragment().and_then(crate::help::decode_fragment);
        let web_form = internal_id == "devdoc/hpm_con" && fragment.as_deref() == Some("审核结果");
        if link.host_str() == Some("docs.hotpe.top")
            && !web_form
            && crate::help::body(internal_id).is_some()
        {
            self.set_help_location(internal_id, fragment.as_deref());
            self.sync_rows(ui);
        } else if matches!(link.scheme(), "https" | "http") && !self.fixture {
            open::that_detached(link.as_str()).context("无法打开文档链接")?;
        }
        Ok(())
    }

    fn sync_notice(&self, ui: &AppWindow) {
        let notice = &self.config.notice;
        ui.set_notice(if notice.show {
            notice.content.as_str().into()
        } else {
            "".into()
        });
        ui.set_notice_kind(notice.kind.as_str().into());
    }

    fn save_config(&mut self) -> Result<()> {
        if self.fixture {
            return Ok(());
        }
        ensure!(!self.config_needs_repair, "请先修复客户端配置文件");
        self.config.save(&self.paths.config)
    }

    fn download_threads(&self) -> u16 {
        self.config.settings.download_threads.clamp(1, 128) as u16
    }

    fn record(&mut self, message: String) {
        if self.log.len() >= 100 {
            self.log.remove(0);
        }
        self.log.push(message);
    }

    fn failed(&mut self, ui: &AppWindow, title: &str, error: anyhow::Error) {
        let message = format!("{error:#}");
        self.record(format!("{title}: {message}"));
        self.notify(ui, "error", title, &message);
    }

    fn notify(&mut self, ui: &AppWindow, kind: &str, title: &str, message: &str) {
        self.notify_for(
            ui,
            kind,
            title,
            message,
            if kind == "error" { 8 } else { 3 },
        );
    }

    fn not_ready(&mut self, ui: &AppWindow, message: &str) {
        self.notify_for(ui, "info", "未准备就绪！", message, 5);
    }

    fn notify_for(&mut self, ui: &AppWindow, kind: &str, title: &str, message: &str, seconds: u8) {
        if self.notifications.row_count() == 0 {
            ui.set_notifications(Rc::clone(&self.notifications).into());
        }
        self.next_notification_id += 1;
        self.notifications.insert(
            0,
            UiNotification {
                id: self.next_notification_id.to_string().into(),
                title: title.into(),
                text: message.into(),
                kind: kind.into(),
                duration: i32::from(seconds),
            },
        );
        self.sync_latest_notification(ui);
    }

    fn dismiss_notification(&self, ui: &AppWindow, id: &str) {
        if id.is_empty() {
            if self.notifications.row_count() > 0 {
                self.notifications.remove(0);
            }
        } else if let Some(index) = self.notifications.iter().position(|notice| notice.id == id) {
            self.notifications.remove(index);
        }
        self.sync_latest_notification(ui);
    }

    fn sync_latest_notification(&self, ui: &AppWindow) {
        if let Some(notice) = self.notifications.row_data(0) {
            ui.set_notification_duration(notice.duration);
            ui.set_notification_kind(notice.kind);
            ui.set_notification_title(notice.title);
            ui.set_notification_text(notice.text);
        } else {
            ui.set_notification_title("".into());
            ui.set_notification_text("".into());
        }
    }

    fn dialog(&mut self, ui: &AppWindow, title: &str, body: &str, pending: Option<Pending>) {
        ui.set_dialog_confirm(pending.is_some());
        self.pending = pending;
        ui.set_dialog_details(Default::default());
        ui.set_dialog_notes(Default::default());
        ui.set_dialog_title(title.into());
        ui.set_dialog_text(body.into());
    }
}

fn eligible_usb(drive: &Drive) -> bool {
    drive.is_usb && !drive.is_system
}

fn usb_write_restriction(drive: &Drive) -> Option<&'static str> {
    if !drive.identity_verified {
        Some("无法验证 U 盘硬件标识。")
    } else if drive.usb_write_blocked {
        Some("当前无法写入此 U 盘。")
    } else {
        None
    }
}

fn has_pe(drive: &Drive) -> bool {
    drive.pe_version.is_some() && drive.root.is_some()
}

fn pe_mount(drive: &Drive) -> Option<&Path> {
    drive.volume_guid_root.as_deref().or(drive.root.as_deref())
}

fn pe_choice_id(drive: &Drive) -> String {
    // A GUID keeps the same volume selected if Windows reassigns its letter.
    let disk = drive
        .volume_guid_root
        .as_ref()
        .and(drive.hardware_identity.as_deref())
        .unwrap_or_else(|| {
            if drive.disk_id.is_empty() {
                &drive.id
            } else {
                &drive.disk_id
            }
        });
    pe_mount(drive).map_or_else(String::new, |root| format!("{disk}@{}", root.display()))
}

fn newer_than(new: &str, old: &str) -> bool {
    matches!((new.parse::<u64>(), old.parse::<u64>()), (Ok(new), Ok(old)) if new > old)
}

fn portable_file_name(value: &str) -> Result<&str> {
    local::validate_basename(value).context("资源文件名无效")?;
    Ok(value)
}

fn client_update_destination(cache: &Path, release: &Release) -> Result<PathBuf> {
    let id = release
        .id
        .parse::<u64>()
        .context("客户端更新版本编号无效")?;
    let file_name = portable_file_name(&release.file_name)?;
    Ok(cache.join("native").join(id.to_string()).join(file_name))
}

fn validate_client_update_root(executable: &Path, root: &Path) -> Result<()> {
    let install_directory = executable.parent().context("无法定位便携客户端目录")?;
    let install_directory = install_directory
        .canonicalize()
        .context("无法读取便携客户端目录")?;
    ensure!(install_directory == root, "请从便携客户端目录运行更新");
    Ok(())
}

fn transfer_label(progress: &DownloadProgress) -> String {
    if progress.speed.is_empty() {
        "请求中...".into()
    } else {
        format!(
            "{}({}\\{},{})",
            progress.speed, progress.downloaded, progress.total, progress.eta
        )
    }
}

fn module_key(drive: &Drive, filename: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    // Earlier candidate caches were keyed by an alias that could move between volumes.
    hash.update(b"pe-volume\0");
    hash.update(pe_choice_id(drive));
    hash.update([0]);
    hash.update(filename.to_lowercase());
    format!("{:x}", hash.finalize())
}

fn module_cache_destination(paths: &LocalPaths, task_id: &str) -> PathBuf {
    paths.temp.join("hpm").join(format!("{task_id}.hpm"))
}

fn current_pe_root(
    paths: &LocalPaths,
    drive: &Drive,
    probe_storage: StorageProbe,
) -> Result<PathBuf> {
    let choice = pe_choice_id(drive);
    let mut matching = probe_storage(paths)?
        .installations
        .into_iter()
        .filter(|item| has_pe(item) && pe_choice_id(item) == choice);
    let current = matching.next().context("目标 HotPE 盘已断开或变更")?;
    ensure!(
        matching.next().is_none() && (current.identity_verified || current.is_system),
        "无法确认目标 HotPE 盘身份"
    );
    current
        .volume_guid_root
        .or(current.root)
        .context("HotPE 盘没有可用路径")
}

fn publish_module(
    source: &Path,
    target: &Path,
    cancel: &AtomicBool,
    legacy: Option<&LegacyHpmPartial>,
    read_root: impl Fn() -> Result<PathBuf>,
) -> Result<()> {
    let root = read_root()?;
    ensure!(!cancel.load(Ordering::Acquire), "下载已取消");
    let file_name = target
        .file_name()
        .and_then(|value| value.to_str())
        .context("模块文件名无效")?;
    let resolved = if legacy.is_some() {
        local::hpm_download_path(&root, file_name)?
    } else {
        local::ensure_hpm_download_path(&root, file_name)?
    };
    ensure!(resolved == target, "目标模块路径已变更");
    let folder = target.parent().context("模块目录无效")?;
    let mut original = std::fs::File::open(source)?;
    let expected = original.metadata()?.len();
    let mut staged = NamedTempFile::new_in(folder)?;
    let copied = std::io::copy(&mut original, &mut staged)?;
    ensure!(copied == expected && copied > 0, "模块文件不完整");
    staged.as_file().sync_all()?;
    let verify = || {
        ensure!(read_root()? == root, "目标 HotPE 盘已断开或变更");
        ensure!(!cancel.load(Ordering::Acquire), "下载已取消");
        Ok(())
    };
    if let Some(legacy) = legacy {
        online::publish_legacy_hpm_partial(legacy, staged, verify)?;
    } else {
        verify()?;
        staged
            .persist_noclobber(target)
            .context("无法保存模块，目标文件可能已存在")?;
    }
    let _ = std::fs::remove_file(source);
    Ok(())
}

fn is_usb_operation(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::InstallUsb | Operation::UpdateUsb | Operation::RestoreUsb
    )
}

fn requires_image(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::InstallSystem
            | Operation::UpdateSystem
            | Operation::InstallUsb
            | Operation::UpdateUsb
    )
}

fn operation_prompt(operation: &Operation) -> (&'static str, &'static str) {
    match operation {
        Operation::InstallUsb => (
            "请确认",
            "由于制作启动U盘会格式化U盘，请备份好数据后再操作！\n继续写入请点[确定]，点[取消]取消写入。",
        ),
        Operation::RestoreUsb => (
            "请确认",
            "还原U盘将进行格式化，请备份好数据后再操作！\n继续还原请点[确定]，点[取消]取消还原。",
        ),
        Operation::UpdateUsb => ("请确认", "将更新当前 U 盘中的 HotPE，继续请点[确定]。"),
        Operation::InstallSystem => ("安装到系统", "是否将 HotPE 安装到系统？"),
        Operation::UpdateSystem => ("更新 HotPE", "是否更新系统中的 HotPE？"),
        Operation::UninstallSystem => ("卸载 HotPE", "是否卸载系统中的 HotPE？"),
        Operation::SetBootWait(_) => ("启动等待时间", "是否保存启动等待时间？"),
    }
}

struct InstallFeedback {
    success_title: &'static str,
    success_body: &'static str,
    failure_title: &'static str,
    failure_help: &'static str,
    duration: u8,
}

fn operation_feedback(operation: Operation) -> InstallFeedback {
    const UPDATED: &str = "使用最新版本的HotPE以获得最好的体验。";
    let (success_title, success_body, failure_title, failure_help) = match operation {
        Operation::InstallUsb => (
            "安装到U盘成功！",
            "重启并从U盘启动以开始使用。",
            "安装到U盘失败！",
            "请更换U盘或插拔后重试。",
        ),
        Operation::RestoreUsb => (
            "U盘还原成功！",
            "qaq，期待你的回归。",
            "U盘还原失败！",
            "请手动还原或插拔后重试。",
        ),
        Operation::UpdateUsb => (
            "更新成功！",
            UPDATED,
            "更新失败！",
            "请手动更新或插拔后重试。",
        ),
        Operation::InstallSystem => ("安装到系统完成！", "", "安装到系统失败！", ""),
        Operation::UpdateSystem => ("HotPE更新完成！", UPDATED, "HotPE更新失败！", ""),
        Operation::UninstallSystem => (
            "HotPE卸载完成！",
            "感谢你的使用！我会改进不足，等待你的回归。",
            "HotPE卸载失败！",
            "",
        ),
        Operation::SetBootWait(_) => ("设置保存成功!", "", "保存设置失败！", ""),
    };
    InstallFeedback {
        success_title,
        success_body,
        failure_title,
        failure_help,
        duration: if is_usb_operation(&operation) { 10 } else { 5 },
    }
}

fn save_iso_path(file_name: &str) -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    {
        let mut dialog = rfd::FileDialog::new()
            .set_title("请选择文件保存位置")
            .set_file_name(file_name)
            .add_filter("镜像文件", &["iso"]);
        if let Some(desktop) = windows_desktop_directory() {
            dialog = dialog.set_directory(desktop);
        }
        Ok(dialog.save_file())
    }
    #[cfg(not(windows))]
    {
        let _ = file_name;
        Err(anyhow::anyhow!("系统保存对话框在 Windows 版运行"))
    }
}

#[cfg(windows)]
fn windows_desktop_directory() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath};

    let mut raw = null_mut();
    // SAFETY: Windows returns an owned, null-terminated UTF-16 path on success.
    let status = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, 0, null_mut(), &mut raw) };
    let path = if status >= 0 && !raw.is_null() {
        // SAFETY: Only read the API's returned buffer up to its terminator.
        let length = (0..)
            .take_while(|&index| unsafe { *raw.add(index) != 0 })
            .count();
        let wide = unsafe { std::slice::from_raw_parts(raw, length) };
        Some(PathBuf::from(OsString::from_wide(wide)))
    } else {
        None
    };
    // SAFETY: This releases Shell's allocation and also accepts a null pointer.
    unsafe { CoTaskMemFree(raw.cast()) };
    path.filter(|folder| folder.is_dir())
}

fn pick_wallpaper() -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    return Ok(rfd::FileDialog::new()
        .set_title("请选择壁纸文件")
        .add_filter("jpg图片文件", &["jpg", "jpeg"])
        .pick_file());
    #[cfg(not(windows))]
    Err(anyhow::anyhow!("系统文件对话框在 Windows 版运行"))
}

fn save_wallpaper_path(source: &Path) -> Result<Option<PathBuf>> {
    #[cfg(windows)]
    return Ok(rfd::FileDialog::new()
        .set_title("保存壁纸")
        .set_file_name(
            source
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("wallpaper.jpg"),
        )
        .add_filter("JPG 图片", &["jpg", "jpeg"])
        .save_file());
    #[cfg(not(windows))]
    {
        let _ = source;
        Err(anyhow::anyhow!("系统保存对话框在 Windows 版运行"))
    }
}

#[cfg(all(test, unix))]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_install_prerequisites_use_legacy_notifications() -> Result<()> {
        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        state.start(&window);
        state.event(
            &window,
            Event::Inventory(Ok(Inventory {
                drives: vec![Drive {
                    id: "usb".into(),
                    is_usb: true,
                    identity_verified: true,
                    ..Drive::default()
                }],
                ..Inventory::default()
            })),
        );

        for action in [
            "install-system",
            "update-system",
            "install-usb",
            "update-usb",
            "export-iso",
        ] {
            state.action(&window, action, "usb");
            assert_eq!(window.get_notification_kind(), "info", "{action}");
            assert_eq!(window.get_notification_title(), "未准备就绪！", "{action}");
            assert_eq!(
                window.get_notification_text(),
                "还未下载相关文件，请到首页下载。"
            );
            assert_eq!(window.get_notification_duration(), 5);
            assert!(state.pending.is_none() && !window.get_locked());
        }

        state.images.push(CachedIso {
            path: temporary.path().join("HotPE.260123.ISO"),
            file_name: "HotPE.260123.ISO".into(),
            release_id: 260123,
            size: 45_056,
        });
        state.dispatch(&window, "install-usb", "usb")?;
        assert!(state.pending.is_some());
        state.event(&window, Event::ImageCache(Ok(Vec::new())));
        state.dispatch(&window, "confirm", "yes")?;
        assert_eq!(window.get_notification_text(), NO_INSTALL_IMAGE);
        assert!(state.pending.is_none() && !window.get_locked());
        assert!(window.get_dialog_title().is_empty());

        state.action(&window, "save-pe-settings", "3");
        assert_eq!(window.get_notification_kind(), "info");
        assert_eq!(
            window.get_notification_text(),
            "还未安装HotPE或插入HotPEU盘。"
        );
        state.action(&window, "navigate", PAGE_HPM);
        let name = state.catalog[0].modules[0].file_name.clone();
        state.action(&window, "hpm-action", &name);
        assert_eq!(window.get_notification_kind(), "info");
        assert_eq!(window.get_notification_title(), "未准备就绪！");
        assert_eq!(window.get_notification_duration(), 5);
        assert!(state.tasks.is_empty() && !window.get_locked());
        Ok(())
    }

    #[test]
    fn install_completion_keeps_legacy_feedback_and_failure_diagnostics() -> Result<()> {
        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        let mut config = Config::default();
        config.settings.boot_wait_seconds = 42;
        config.save(&state.paths.config)?;

        for (operation, title, message, seconds) in [
            (
                Operation::InstallSystem,
                "安装到系统完成！",
                "每次重启都有42S的等待时间。",
                5,
            ),
            (
                Operation::InstallUsb,
                "安装到U盘成功！",
                "重启并从U盘启动以开始使用。",
                10,
            ),
            (
                Operation::RestoreUsb,
                "U盘还原成功！",
                "qaq，期待你的回归。",
                10,
            ),
            (
                Operation::UpdateUsb,
                "更新成功！",
                "使用最新版本的HotPE以获得最好的体验。",
                10,
            ),
        ] {
            state.busy = Some("测试安装");
            window.set_locked(true);
            window.set_flow_step(2);
            state.event(&window, Event::Finished(operation, Ok(())));
            assert_eq!(window.get_notification_kind(), "success");
            assert_eq!(window.get_notification_title(), title);
            assert_eq!(window.get_notification_text(), message);
            assert_eq!(window.get_notification_duration(), seconds);
            assert!(state.busy.is_none() && !window.get_locked());
            assert_eq!(window.get_flow_step(), -1);
        }

        state.event(
            &window,
            Event::Finished(Operation::UpdateUsb, Err(anyhow::anyhow!("夹具校验失败"))),
        );
        assert_eq!(window.get_notification_kind(), "error");
        assert_eq!(window.get_notification_title(), "更新失败！");
        assert_eq!(
            window.get_notification_text(),
            "请手动更新或插拔后重试。\n夹具校验失败"
        );
        assert_eq!(window.get_notification_duration(), 10);
        assert!(state.log.iter().any(|line| line.contains("夹具校验失败")));
        Ok(())
    }

    #[test]
    fn usb_actions_bind_the_emitted_disk_to_selection_and_confirmation() -> Result<()> {
        use slint::Model;

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        let first = Drive {
            id: "first-disk".into(),
            disk_number: 3,
            name: "测试 U 盘".into(),
            size_label: "32 GB".into(),
            is_usb: true,
            identity_verified: true,
            mounted_roots: [r"E:\", r"F:\"].map(PathBuf::from).into(),
            ..Drive::default()
        };
        let second = Drive {
            id: "second-disk".into(),
            disk_number: 5,
            mounted_roots: Vec::new(),
            root: Some(PathBuf::from(r"G:\")),
            ..first.clone()
        };
        let system = Drive {
            id: "system-disk".into(),
            is_system: true,
            ..first.clone()
        };
        state.event(
            &window,
            Event::Inventory(Ok(Inventory {
                drives: vec![first, second, system],
                ..Inventory::default()
            })),
        );
        state.images.push(CachedIso {
            path: temporary.path().join("HotPE.260123.ISO"),
            file_name: "HotPE.260123.ISO".into(),
            release_id: 260123,
            size: 0,
        });
        let list = window.get_drives();
        assert_eq!(list.row_count(), 2);
        let first_label = list.row_data(0).unwrap().label;
        assert_eq!(first_label.as_str(), "3:测试 U 盘(32 GB,E:,F:)");
        assert_eq!(
            list.row_data(1).unwrap().label.as_str(),
            "5:测试 U 盘(32 GB,G:)"
        );

        let error = state
            .dispatch(&window, "select-drive", "system-disk")
            .unwrap_err();
        assert!(error.to_string().contains("目标 U 盘已变更"));
        state.dispatch(&window, "install-usb", "first-disk")?;
        assert!(window.get_dialog_text().ends_with(first_label.as_str()));
        assert!(matches!(
            state.pending.as_ref(),
            Some(Pending::Install(Operation::InstallUsb, Some(id))) if id == "first-disk"
        ));

        state.dispatch(&window, "select-drive", "second-disk")?;
        let error = state.dispatch(&window, "confirm", "yes").unwrap_err();
        assert!(error.to_string().contains("目标 U 盘已变更"));
        assert!(state.pending.is_none());
        assert!(window.get_dialog_title().is_empty());

        for action in ["install-usb", "update-usb", "restore-usb"] {
            let error = state.dispatch(&window, action, "first-disk").unwrap_err();
            assert!(error.to_string().contains("目标 U 盘已变更"));
        }
        let error = state.dispatch(&window, "restore-usb", "").unwrap_err();
        assert!(error.to_string().contains("请插入并选择 U 盘"));
        assert!(state.pending.is_none() && state.busy.is_none());
        Ok(())
    }

    #[test]
    fn usb_write_preflight_keeps_unverified_and_blocked_disks_visible() -> Result<()> {
        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        let mut inventory = Inventory {
            drives: vec![
                Drive {
                    id: "disk-1:unverified".into(),
                    name: "USB 1".into(),
                    is_usb: true,
                    ..Drive::default()
                },
                Drive {
                    id: "read-only-usb".into(),
                    name: "USB 2".into(),
                    is_usb: true,
                    identity_verified: true,
                    usb_write_blocked: true,
                    ..Drive::default()
                },
                Drive {
                    id: "writable-usb".into(),
                    name: "USB 3".into(),
                    is_usb: true,
                    identity_verified: true,
                    ..Drive::default()
                },
            ],
            ..Inventory::default()
        };
        state.event(&window, Event::Inventory(Ok(inventory.clone())));
        state.dispatch(&window, "navigate", "SetupToUDisk")?;
        assert_eq!(window.get_drives().row_count(), 3);

        for (id, reason) in [
            ("disk-1:unverified", "无法验证 U 盘硬件标识。"),
            ("read-only-usb", "当前无法写入此 U 盘。"),
        ] {
            state.dispatch(&window, "select-drive", id)?;
            assert_eq!(window.get_selected_drive(), id);
            assert_eq!(window.get_usb_write_restriction(), reason);
            for action in ["install-usb", "update-usb", "restore-usb"] {
                let error = state.dispatch(&window, action, id).unwrap_err();
                assert_eq!(error.to_string(), reason);
                assert!(state.pending.is_none() && state.busy.is_none());
            }
        }

        state.dispatch(&window, "select-drive", "writable-usb")?;
        assert!(window.get_usb_write_restriction().is_empty());
        state.dispatch(&window, "restore-usb", "writable-usb")?;
        assert!(window.get_dialog_confirm());
        inventory.drives[2].usb_write_blocked = true;
        state.event(&window, Event::Inventory(Ok(inventory)));
        let error = state.dispatch(&window, "confirm", "yes").unwrap_err();
        assert_eq!(error.to_string(), "当前无法写入此 U 盘。");
        assert!(state.pending.is_none() && state.busy.is_none());
        Ok(())
    }

    #[test]
    fn cancelling_hpm_cleans_only_its_owned_partial_cache() -> Result<()> {
        use slint::Model;
        use std::fs;

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), false)?;
        state.fixture_catalog();
        state.page = "TaskMgr".into();
        let window = AppWindow::new()?;

        let module = state.catalog[0].modules[0].clone();
        let volume = temporary.path().join("fixture-usb");
        let drive = Drive {
            id: "fixture-media".into(),
            root: Some(volume.clone()),
            ..Drive::default()
        };
        let task_id = module_key(&drive, &module.file_name);
        let complete = module_cache_destination(&state.paths, &task_id);
        let cache = complete.parent().unwrap();
        let partial = cache.join(format!("{task_id}.hpm.part"));
        let control = cache.join(format!("{task_id}.hpm.part.aria2"));
        let unrelated = cache.join("another-module.hpm.part");
        fs::create_dir_all(cache)?;
        fs::write(&partial, b"partial staged data")?;
        fs::write(&complete, b"verified staged module")?;
        fs::write(&unrelated, b"unrelated partial data")?;
        fs::create_dir(&control)?;

        let modules = volume.join("HotProgMods");
        fs::create_dir_all(&modules)?;
        let old_partial = modules.join(&module.file_name);
        let old_control = modules.join(format!("{}.aria2", module.file_name));
        fs::write(&old_partial, b"legacy incomplete module")?;
        fs::write(&old_control, b"legacy resume data")?;
        let transfer = || ModuleTransfer {
            queue_order: 0,
            module: module.clone(),
            drive: drive.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            discard_on_cancel: false,
            progress: None,
            error: None,
        };
        let early_failure = || {
            Event::ModuleFinished(
                task_id.clone(),
                Err(anyhow::anyhow!("目标 HotPE 盘已断开或变更")),
            )
        };
        state.tasks.insert(task_id.clone(), transfer());
        state.sync_page(&window);

        state.action(&window, "hpm-aux", &task_id);
        assert!(state.tasks[&task_id].cancel.load(Ordering::Acquire));
        state.event(
            &window,
            Event::ModuleProgress(
                task_id.clone(),
                DownloadProgress {
                    percentage: 66,
                    ..DownloadProgress::default()
                },
            ),
        );
        assert!(state.tasks[&task_id].progress.is_none());
        assert_eq!(fs::read(&partial)?, b"partial staged data");
        assert!(!state.close(&window));
        assert!(state.closing);
        state.event(&window, early_failure());
        assert!(!state.closing);
        assert_eq!(window.get_notification_title().as_str(), "取消下载失败");
        assert!(state.tasks[&task_id].error.is_some());
        assert_eq!(window.get_items().row_count(), 1);

        state.action(&window, "hpm-aux", &task_id);
        assert_eq!(window.get_notification_title().as_str(), "操作失败");
        assert!(
            window
                .get_notification_text()
                .contains("清理模块下载暂存文件")
        );
        assert_eq!(window.get_items().row_count(), 1);
        assert_eq!(fs::read(&partial)?, b"partial staged data");

        fs::remove_dir(&control)?;
        fs::write(&control, b"native resume data")?;
        state.action(&window, "hpm-aux", &task_id);
        assert_eq!(window.get_items().row_count(), 0);
        assert!(!state.tasks.contains_key(&task_id));
        assert!(!partial.exists() && !control.exists());

        for has_partial in [true, false] {
            if has_partial {
                fs::write(&partial, b"partial staged data")?;
                fs::write(&control, b"native resume data")?;
            }
            state.tasks.insert(task_id.clone(), transfer());
            state.action(&window, "hpm-aux", &task_id);
            state.event(&window, early_failure());
            assert_eq!(window.get_items().row_count(), 0);
            assert!(!state.tasks.contains_key(&task_id));
            assert!(!partial.exists() && !control.exists());
        }
        assert_eq!(fs::read(complete)?, b"verified staged module");
        assert_eq!(fs::read(unrelated)?, b"unrelated partial data");
        assert_eq!(fs::read(old_partial)?, b"legacy incomplete module");
        assert_eq!(fs::read(old_control)?, b"legacy resume data");
        Ok(())
    }

    #[test]
    fn native_callbacks_reach_the_controller_and_update_models() -> Result<()> {
        use slint::{ComponentHandle, Model};
        use std::{cell::RefCell, rc::Rc};

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let state = Rc::new(RefCell::new(Controller::new(
            temporary.path().to_owned(),
            true,
        )?));
        let window = AppWindow::new()?;
        let weak = window.as_weak();
        let controller = Rc::clone(&state);
        window.on_action(move |action, value| {
            if let Some(window) = weak.upgrade() {
                controller.borrow_mut().action(&window, &action, &value);
            }
        });
        state.borrow_mut().start(&window);

        assert_eq!(window.get_home_state().as_str(), "ready");
        window.invoke_action("search".into(), "ZIP".into());
        assert_eq!(window.get_active_page().as_str(), "HPMDl");
        assert_eq!(window.get_selected_category().as_str(), "search");
        let matches = window.get_items();
        assert_eq!(matches.row_count(), 1);
        assert_eq!(matches.row_data(0).unwrap().title.as_str(), "7-Zip");

        window.invoke_action("navigate".into(), "Setting".into());
        window.invoke_action("set-theme".into(), "dark".into());
        window.invoke_action("save-client-settings".into(), "32".into());
        assert!(window.get_dark());
        assert_eq!(window.get_download_threads().as_str(), "32");
        assert!(!temporary.path().join("resources/config.json").exists());

        window.invoke_action("navigate".into(), "Docs".into());
        assert_eq!(window.get_items().row_count(), 0);
        window.invoke_action("help-open".into(), "course/install".into());
        assert_eq!(state.borrow().help_topic, "course/install");
        assert_eq!(
            window.get_categories().row_data(0).unwrap().id,
            "course/down"
        );
        assert_eq!(
            window.get_categories().row_data(1).unwrap().id,
            "course/intohotpe"
        );
        let markdown = crate::help::display_markdown("course/install").unwrap();
        assert_eq!(
            window.get_docs_text(),
            slint::StyledText::from_markdown(&markdown)?
        );
        window.invoke_action("help-link".into(), "/course/intohotpe.html".into());
        assert_eq!(state.borrow().help_topic, "course/intohotpe");
        window.invoke_action("help-search".into(), "zzzz-search-example".into());
        assert_eq!(window.get_items().row_count(), 0);
        window.invoke_action("navigate".into(), "Home".into());
        window.invoke_action("navigate".into(), "Docs".into());
        assert_eq!(window.get_items().row_count(), 0);

        state.borrow_mut().busy = Some("写入");
        window.invoke_action("navigate".into(), "Home".into());
        assert_eq!(window.get_active_page().as_str(), "Docs");
        assert_eq!(
            window.get_notification_text().as_str(),
            "请任务结束后再切换页面"
        );
        Ok(())
    }

    #[test]
    fn stale_installation_picker_selection_keeps_the_remaining_installation() -> Result<()> {
        use slint::Model;

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        let installation = |id: &str, volume: &str| Drive {
            id: id.into(),
            disk_id: "shared-disk".into(),
            root: Some(temporary.path().join(volume)),
            pe_version: Some("260101".into()),
            ..Drive::default()
        };
        let previous_remaining = installation("old-secondary-id", "remaining");
        let removed = installation("alias-of-first-installation", "removed");
        let remaining = installation("alias-of-first-installation", "remaining");
        let removed_choice = pe_choice_id(&removed);
        let remaining_choice = pe_choice_id(&remaining);
        assert_eq!(pe_choice_id(&previous_remaining), remaining_choice);
        assert_ne!(removed_choice, remaining_choice);
        state.start(&window);
        state.event(
            &window,
            Event::Inventory(Ok(Inventory {
                installations: vec![previous_remaining, removed],
                ..Inventory::default()
            })),
        );
        state.action(&window, "navigate", "Setting");
        assert_eq!(window.get_selected_pe_drive(), removed_choice);
        state.action(&window, "choose-pe-drive", "");
        assert!(window.get_choose_pe_drive());

        state.event(
            &window,
            Event::Inventory(Ok(Inventory {
                installations: vec![remaining],
                ..Inventory::default()
            })),
        );
        for invalid in [removed_choice.as_str(), ""] {
            state.action(&window, "select-pe-drive", invalid);
            assert_eq!(window.get_selected_pe_drive(), remaining_choice);
            assert_eq!(window.get_pe_drives().row_count(), 1);
            assert!(window.get_choose_pe_drive());
            assert!(window.get_notification_text().contains("HotPE 安装已变更"));
        }
        state.action(&window, "select-pe-drive", &remaining_choice);
        assert_eq!(window.get_selected_pe_drive(), remaining_choice);
        assert!(!window.get_choose_pe_drive());

        state.action(&window, "choose-pe-drive", "");
        state.event(&window, Event::Inventory(Ok(Inventory::default())));
        assert!(window.get_selected_pe_drive().is_empty());
        assert!(!window.get_choose_pe_drive());
        Ok(())
    }

    #[test]
    fn initial_home_waits_for_both_scans_and_failed_refresh_removes_stale_media() -> Result<()> {
        use slint::Model;

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        for cache_first in [false, true] {
            let mut state = Controller::new(temporary.path().to_owned(), true)?;
            let window = AppWindow::new()?;
            window.set_loading(true);
            state.probing = true;
            state.initial_cache_pending = true;
            let inventory = Inventory {
                drives: vec![Drive {
                    id: "usb".into(),
                    is_usb: true,
                    ..Drive::default()
                }],
                installations: ["one", "two"]
                    .map(|id| Drive {
                        id: id.into(),
                        root: Some(temporary.path().join(id)),
                        pe_version: Some("260101".into()),
                        ..Drive::default()
                    })
                    .to_vec(),
                ..Inventory::default()
            };
            let selected_pe = pe_choice_id(&inventory.installations[1]);
            let scans = [
                Event::ImageCache(Ok(Vec::new())),
                Event::Inventory(Ok(inventory)),
            ];
            let mut scans = scans.into_iter();
            let (first, second) = if cache_first {
                (scans.next().unwrap(), scans.next().unwrap())
            } else {
                let cache = scans.next().unwrap();
                (scans.next().unwrap(), cache)
            };
            state.event(&window, first);
            assert!(window.get_loading());
            assert!(!window.get_choose_pe_drive());
            state.event(&window, second);
            assert!(!window.get_loading());
            assert!(window.get_choose_pe_drive());
            assert_eq!(window.get_pe_drives().row_count(), 2);
            assert_eq!(window.get_selected_drive(), "usb");
            assert_eq!(window.get_selected_pe_drive(), selected_pe);

            state.probing = true;
            state.event(&window, Event::Inventory(Err(anyhow::anyhow!("fixture"))));
            assert_eq!(window.get_pe_drives().row_count(), 0);
            assert!(!window.get_choose_pe_drive());
            assert!(window.get_selected_drive().is_empty());
            assert!(window.get_selected_pe_drive().is_empty());
            assert!(state.pe_drive().is_none());
        }
        Ok(())
    }

    #[test]
    fn client_update_waits_for_downloads_and_late_cancel_keeps_committed_success() -> Result<()> {
        use slint::Model;

        i_slint_backend_testing::init_no_event_loop();
        let temporary = tempfile::tempdir()?;
        let mut state = Controller::new(temporary.path().to_owned(), true)?;
        let window = AppWindow::new()?;
        state.start(&window);
        let release = Release {
            id: "260901".into(),
            name: "HotPE Client".into(),
            push_time: "2026-09-01".into(),
            body: "# 更新日志\n\n- 兼容旧版本".into(),
            size: Some(4096),
            file_name: "HotPE_Client.7z".into(),
            ..Release::default()
        };
        let module = state.catalog[0].modules[0].clone();
        let cancel = Arc::new(AtomicBool::new(false));
        state.tasks.insert(
            "active".into(),
            ModuleTransfer {
                queue_order: 0,
                module,
                drive: Drive::default(),
                cancel: Arc::clone(&cancel),
                discard_on_cancel: false,
                progress: None,
                error: None,
            },
        );
        state.event(
            &window,
            Event::Updates(
                Ok(Box::new(Updates {
                    client: Some(release),
                    pe: None,
                })),
                false,
            ),
        );
        assert!(state.pending.is_none());
        assert!(window.get_dialog_details().row_count() == 0);

        cancel.store(true, Ordering::Release);
        state.event(&window, Event::ModuleFinished("active".into(), Ok(())));
        assert!(state.tasks.is_empty());
        assert!(window.get_notification_text().starts_with("模块安装成功："));
        assert!(matches!(
            state.pending,
            Some(Pending::DownloadUpdate(UpdateKind::Client, _))
        ));
        let details = window.get_dialog_details();
        assert_eq!(details.row_count(), 4);
        assert_eq!(
            details.row_data(0).unwrap().label,
            "HotPE Client (id260901)"
        );
        assert_eq!(details.row_data(2).unwrap().label, "2026-09-01");
        state.dispatch(&window, "confirm", "no")?;
        assert!(state.pending.is_none());
        assert_eq!(window.get_dialog_details().row_count(), 0);
        assert_eq!(window.get_dialog_notes(), Default::default());
        Ok(())
    }

    #[test]
    fn client_download_cache_is_separate_per_release_and_from_legacy_packages() -> Result<()> {
        let cache = Path::new("client-cache");
        let mut release = Release {
            id: "260901".into(),
            file_name: "HotPE_Client.7z".into(),
            ..Release::default()
        };
        let first = client_update_destination(cache, &release)?;
        release.id = "260902".into();
        let second = client_update_destination(cache, &release)?;
        assert_eq!(
            first,
            cache.join("native").join("260901").join(&release.file_name)
        );
        assert_ne!(first, second);
        assert_ne!(first, cache.join(&release.file_name));
        release.id = "../legacy".into();
        assert!(client_update_destination(cache, &release).is_err());
        Ok(())
    }

    #[test]
    fn release_comparison_is_numeric() {
        assert!(newer_than("260101", "251209"));
        assert!(!newer_than("99", "100"));
        assert!(!newer_than("invalid", "1"));
    }

    #[test]
    fn remote_file_name_is_one_portable_component() {
        assert!(portable_file_name("HotPE.260101.ISO").is_ok());
        assert!(portable_file_name("软件 模块.HPM").is_ok());
        for invalid in ["../x", "x\\y", "x:stream", "x. ", "x\n", "NUL.7z"] {
            assert!(portable_file_name(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn module_tasks_follow_both_volume_and_file_name() {
        let first = Drive {
            id: "disk-1".into(),
            disk_id: "disk-1".into(),
            hardware_identity: Some("same-hardware".into()),
            root: Some(PathBuf::from(r"F:\")),
            volume_guid_root: Some(PathBuf::from("volume-a")),
            ..Drive::default()
        };
        let remounted = Drive {
            id: "disk-2".into(),
            disk_id: "disk-2".into(),
            root: Some(PathBuf::from(r"G:\")),
            ..first.clone()
        };
        let replacement = Drive {
            volume_guid_root: Some(PathBuf::from("volume-b")),
            ..first.clone()
        };
        assert_eq!(module_key(&first, "A.HPM"), module_key(&remounted, "a.hpm"));
        assert_ne!(module_key(&first, "A.HPM"), module_key(&first, "B.HPM"));
        assert_ne!(
            module_key(&first, "A.HPM"),
            module_key(&replacement, "a.hpm")
        );
    }

    #[test]
    fn write_target_recheck_uses_the_original_volume_under_a_new_letter() -> Result<()> {
        fn snapshot(paths: &LocalPaths) -> Result<Inventory> {
            let replacement = paths.root.join("replaced").exists();
            let volume = if replacement { "volume-b" } else { "volume-a" };
            let letter = if replacement { r"F:\" } else { r"G:\" };
            Ok(Inventory {
                installations: vec![Drive {
                    id: "disk-5".into(),
                    disk_id: "disk-5".into(),
                    hardware_identity: Some("usb-hardware".into()),
                    identity_verified: true,
                    root: Some(PathBuf::from(letter)),
                    volume_guid_root: Some(paths.root.join(volume)),
                    pe_version: Some("260101".into()),
                    ..Drive::default()
                }],
                ..Inventory::default()
            })
        }

        let temporary = tempfile::tempdir()?;
        let paths = LocalPaths::new(temporary.path().to_owned());
        let original = Drive {
            id: "disk-1".into(),
            disk_id: "disk-1".into(),
            hardware_identity: Some("usb-hardware".into()),
            identity_verified: true,
            root: Some(PathBuf::from(r"F:\")),
            volume_guid_root: Some(paths.root.join("volume-a")),
            pe_version: Some("260101".into()),
            ..Drive::default()
        };
        assert_eq!(
            current_pe_root(&paths, &original, snapshot)?,
            paths.root.join("volume-a")
        );
        std::fs::write(paths.root.join("replaced"), [])?;
        assert!(current_pe_root(&paths, &original, snapshot).is_err());
        Ok(())
    }
}
