use std::rc::Rc;

use slint::{ModelRc, SharedString, VecModel};

use super::*;
use crate::{UiOption, UiRow};

impl Controller {
    pub(super) fn sync_page(&self, ui: &AppWindow) {
        ui.set_active_page(self.page.as_str().into());
        let home_state = if self.fixture || !self.images.is_empty() && self.pe_drive().is_some() {
            "ready"
        } else if self.images.is_empty() {
            "noDown"
        } else {
            "noSetup"
        };
        ui.set_home_state(home_state.into());
        let selected_usb = self.selected_usb();
        let drive = if self.page == "SetupToUDisk" {
            selected_usb
        } else {
            self.inventory.as_ref().and_then(Inventory::system_drive)
        };
        let installed = drive.is_some_and(has_pe);
        ui.set_installed(installed);
        ui.set_has_update(
            drive
                .and_then(|drive| drive.pe_version.as_deref())
                .zip(self.images.first())
                .is_some_and(|(version, image)| newer_than(&image.release_id.to_string(), version)),
        );
        let usb = self
            .inventory
            .iter()
            .flat_map(|inventory| &inventory.drives)
            .filter(|drive| eligible_usb(drive))
            .map(drive_option);
        ui.set_drives(model(usb));
        ui.set_selected_drive(self.selected_usb.as_deref().unwrap_or("").into());
        ui.set_usb_write_restriction(
            selected_usb
                .and_then(usb_write_restriction)
                .unwrap_or_default()
                .into(),
        );
        let pe = self
            .inventory
            .iter()
            .flat_map(|inventory| &inventory.installations)
            .filter(|drive| has_pe(drive))
            .map(|drive| UiOption {
                id: pe_choice_id(drive).into(),
                label: drive
                    .root
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
                    .into(),
            });
        ui.set_pe_drives(model(pe));
        ui.set_selected_pe_drive(self.selected_pe.as_deref().unwrap_or("").into());
        ui.set_boot_wait_visible(self.selected_pe_is_system_installation());
        ui.set_task_count(i32::try_from(self.tasks.len()).unwrap_or(i32::MAX));
        let enabled = self.modules.iter().filter(|module| module.enabled).count();
        ui.set_enabled_count(i32::try_from(enabled).unwrap_or(i32::MAX));
        ui.set_disabled_count(i32::try_from(self.modules.len() - enabled).unwrap_or(i32::MAX));
        self.sync_rows(ui);
    }

    pub(super) fn sync_rows(&self, ui: &AppWindow) {
        let items = match self.page.as_str() {
            PAGE_HPM => self.catalog_rows(ui),
            "HPMMgr" => self.modules.iter().map(local_row).collect(),
            "TaskMgr" => {
                let mut tasks = self.tasks.iter().collect::<Vec<_>>();
                tasks.sort_unstable_by_key(|(_, task)| task.queue_order);
                tasks
                    .into_iter()
                    .map(|(id, task)| task_row(id, task))
                    .collect()
            }
            "Docs" => {
                if ui.get_docs_search_query().as_str() != self.help_query.as_str() {
                    ui.set_docs_search_query(self.help_query.as_str().into());
                }
                ui.set_categories(model(help_neighbors(&self.help_topic)));
                ui.set_selected_category(self.help_topic.as_str().into());
                let markdown = crate::help::display_markdown(&self.help_topic)
                    .unwrap_or_else(|| DEFAULT_HELP.to_owned());
                let text = help_text(&markdown);
                if ui.get_docs_text() != text {
                    ui.set_docs_text(text);
                }
                ui.set_docs_anchor_prefix(help_text(&self.help_anchor_prefix));
                help_rows(&self.help_query, &self.help_topic)
            }
            _ => Vec::new(),
        };
        ui.set_items(model(items));
        if self.page == "Docs" {
            ui.set_docs_scroll_revision(self.help_scroll_revision);
        }
    }

    fn catalog_rows(&self, ui: &AppWindow) -> Vec<UiRow> {
        let search = (!self.catalog_query.is_empty()).then(|| UiOption {
            id: "search".into(),
            label: "搜索".into(),
        });
        let categories = search
            .into_iter()
            .chain(
                self.catalog
                    .iter()
                    .enumerate()
                    .map(|(index, category)| UiOption {
                        id: index.to_string().into(),
                        label: category.name.as_str().into(),
                    }),
            )
            .collect::<Vec<_>>();
        if !ui.get_categories().iter().eq(categories.iter().cloned()) {
            // Replacing an unchanged model also drops the focused category row.
            ui.set_categories(model(categories));
        }
        ui.set_selected_category(self.category.as_str().into());

        let modules = if self.category == "search" {
            let query = self.catalog_query.to_lowercase();
            self.catalog
                .iter()
                .filter(|cat| cat.name != "推荐")
                .flat_map(|cat| &cat.modules)
                .filter(|module| {
                    format!("{}{}{}", module.name, module.description, module.maker)
                        .to_lowercase()
                        .contains(&query)
                })
                .collect::<Vec<_>>()
        } else {
            self.category
                .parse::<usize>()
                .ok()
                .and_then(|index| self.catalog.get(index))
                .map(|category| category.modules.iter().collect::<Vec<_>>())
                .unwrap_or_default()
        };

        let installed = self
            .modules
            .iter()
            .map(|module| catalog_module_file(&module.file_name))
            .collect::<std::collections::HashSet<_>>();
        let selected = self.pe_drive();
        modules
            .into_iter()
            .map(|module| {
                let installed = installed.contains(&catalog_module_file(&module.file_name));
                let transfer = selected
                    .and_then(|drive| self.tasks.get(&module_key(drive, &module.file_name)));
                let (label, status, progress) = if installed {
                    ("", "已安装", -1.0)
                } else if let Some(transfer) = transfer {
                    if transfer.error.is_some() {
                        ("", "出错", -1.0)
                    } else {
                        (
                            "",
                            "下载中",
                            transfer.progress.as_ref().map_or(0.0, percentage),
                        )
                    }
                } else {
                    ("下载", "", -1.0)
                };
                UiRow {
                    id: module.file_name.as_str().into(),
                    title: module.name.as_str().into(),
                    detail: online_detail(module).into(),
                    description: module.description.as_str().into(),
                    status: status.into(),
                    action: label.into(),
                    auxiliary: "".into(),
                    enabled: !installed && transfer.is_none(),
                    progress,
                }
            })
            .collect()
    }

    pub(super) fn sync_settings(&self, ui: &AppWindow) {
        ui.set_theme_mode(self.config.settings.theme_mode.as_str().into());
        ui.set_download_threads(self.config.settings.download_threads.to_string().into());
        ui.set_boot_wait(self.config.settings.boot_wait_seconds.clamp(3, 600) as i32);
    }

    pub(super) fn sync_wallpaper(&self, ui: &AppWindow) {
        let wallpaper = self
            .wallpaper
            .as_deref()
            .and_then(|path| slint::Image::load_from_path(path).ok());
        ui.set_wallpaper(wallpaper.unwrap_or_default());
    }

    pub(super) fn fixture_catalog(&mut self) {
        let modules = [
            (
                "傲梅分区助手",
                "分区与磁盘管理工具",
                "AOMEI",
                "10.9",
                "系统工具",
            ),
            (
                "DiskGenius",
                "磁盘分区和数据恢复",
                "DiskGenius",
                "6.0",
                "系统工具",
            ),
            (
                "7-Zip",
                "常用压缩文件管理",
                "Igor Pavlov",
                "24.09",
                "常用工具",
            ),
            ("Notepad++", "文本编辑器", "Notepad++", "8.7", "常用工具"),
        ];
        let make_module = |index: usize| {
            let (name, description, maker, version, _) = modules[index];
            HpmModule {
                file_name: format!("{name}_{maker}_{version}_{description}.HPM"),
                name: name.into(),
                maker: maker.into(),
                version: version.into(),
                description: description.into(),
                modified: "2026-09-20".into(),
                size: Some(24_000_000),
                download_url: String::new(),
            }
        };
        self.catalog = [
            ("推荐", vec![make_module(0), make_module(2)]),
            ("系统工具", vec![make_module(0), make_module(1)]),
            ("常用工具", vec![make_module(2), make_module(3)]),
        ]
        .into_iter()
        .map(|(name, modules)| HpmCategory {
            name: name.into(),
            modules,
        })
        .collect();
    }
}

fn help_text(markdown: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(markdown)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(markdown))
}

fn help_rows(search: &str, current: &str) -> Vec<UiRow> {
    let search = search.trim();
    if !search.is_empty() {
        return crate::help::ranked_search(search)
            .into_iter()
            .filter_map(|(reference, titles)| {
                let (heading, parents) = titles.split_last()?;
                Some(UiRow {
                    id: reference.into(),
                    title: heading.as_str().into(),
                    detail: parents.join(" › ").into(),
                    action: "help-open".into(),
                    progress: -1.0,
                    ..Default::default()
                })
            })
            .collect();
    }

    if current == crate::help::HOME_TOPIC {
        return Vec::new();
    }
    crate::help::sidebar_topics()
        .map(|topic| UiRow {
            id: topic.id.into(),
            title: topic.title.into(),
            detail: topic.section.into(),
            enabled: topic.id == current,
            progress: -1.0,
            ..Default::default()
        })
        .collect()
}

pub(super) fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items.into_iter().collect::<Vec<_>>())).into()
}

fn catalog_module_file(file_name: &str) -> String {
    let file = file_name.to_lowercase();
    if file.ends_with(".hpm.off") {
        return file[..file.len() - ".off".len()].to_owned();
    }
    file
}

fn help_neighbors(current: &str) -> [UiOption; 2] {
    crate::help::page_neighbors(current).map(|topic| {
        topic.map_or_else(UiOption::default, |topic| UiOption {
            id: topic.id.into(),
            label: topic.title.into(),
        })
    })
}

fn drive_option(drive: &Drive) -> UiOption {
    UiOption {
        id: drive.id.as_str().into(),
        label: usb_drive_label(drive).into(),
    }
}

pub(super) fn usb_drive_label(drive: &Drive) -> String {
    let paths = if drive.mounted_roots.is_empty() {
        drive.root.as_slice()
    } else {
        &drive.mounted_roots
    };
    let mut label = format!("{}:{}({}", drive.disk_number, drive.name, drive.size_label);
    for path in paths {
        let path = path.to_string_lossy();
        let path = match path.as_bytes() {
            [letter, b':', b'\\' | b'/'] if letter.is_ascii_alphabetic() => &path[..2],
            _ => &path,
        };
        label.push(',');
        label.push_str(path);
    }
    label.push(')');
    label
}

fn online_detail(module: &HpmModule) -> String {
    format!(
        "{} | {} | {}",
        module.version,
        module.maker,
        module.size.map_or_else(|| "—".to_owned(), format_size)
    )
}

fn local_row(module: &LocalHpm) -> UiRow {
    UiRow {
        id: module.file_name.as_str().into(),
        title: module.name.as_str().into(),
        detail: format!(
            "{} | {} | {}",
            module.version,
            module.maker,
            format_size(module.size)
        )
        .into(),
        description: module.description.as_str().into(),
        status: if module.description.contains("[PreInstall]") {
            "预装"
        } else {
            ""
        }
        .into(),
        action: if module.enabled { "禁用" } else { "启用" }.into(),
        auxiliary: "删除".into(),
        enabled: module.enabled,
        progress: -1.0,
    }
}

fn task_row(id: &str, task: &ModuleTransfer) -> UiRow {
    let failed = task.error.is_some();
    let status = task
        .error
        .as_deref()
        .map(|error| format!("下载出错:{error}"))
        .or_else(|| {
            let progress = task.progress.as_ref()?;
            if progress.speed.is_empty() || progress.eta.is_empty() {
                return None;
            }
            Some(format!(
                "下载中：{}%({})|剩余时间:{} | {}/{}",
                progress.percentage,
                progress.speed.replace("iB", "B"),
                progress.eta,
                progress.downloaded.replace("iB", "B"),
                progress.total.replace("iB", "B"),
            ))
        })
        .unwrap_or_else(|| "请求中...".to_owned());
    UiRow {
        id: id.into(),
        title: task.module.name.as_str().into(),
        detail: online_detail(&task.module).into(),
        description: SharedString::default(),
        status: status.into(),
        action: if failed { "重试" } else { "" }.into(),
        auxiliary: "取消".into(),
        enabled: failed,
        progress: task
            .progress
            .as_ref()
            .filter(|_| !failed)
            .map_or(-1.0, percentage),
    }
}

fn percentage(progress: &DownloadProgress) -> f32 {
    f32::from(progress.percentage)
}

pub(super) fn format_size(size: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let unit = UNITS
        .iter()
        .enumerate()
        .rev()
        .find(|(index, _)| size >= 1024_u64.pow(*index as u32))
        .map_or(0, |(index, _)| index);
    let display = (size as f64) / 1024_f64.powi(unit as i32);
    format!("{display:.2}{}", UNITS[unit])
}

const DEFAULT_HELP: &str = "HotPE 使用帮助\n\n首页：下载 HotPE 镜像，查看本机已安装状态。\n\n安装到 U 盘：插入 U 盘后，在“安装到U盘”页选择设备并确认操作。\n\n安装到系统：在启动菜单中添加 HotPE 启动项。\n\n生成 ISO 镜像：把已下载的 HotPE 镜像导出到所选位置。\n\n模块：下载、管理和启用 HPM 模块，查看下载任务。";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_matches_disabled_modules_case_insensitively() {
        assert_eq!(
            catalog_module_file("模块_ČESKÝ.HPM.OFF"),
            catalog_module_file("模块_český.hpm")
        );
        assert_ne!(
            catalog_module_file("模块.hpm.backup.hpm.off"),
            catalog_module_file("模块.hpm")
        );
    }

    #[test]
    fn help_footer_uses_the_pinned_sidebar_order_and_unlisted_fallback() {
        let [previous, next] = help_neighbors("started");
        assert!(previous.id.is_empty());
        assert_eq!(next.id.as_str(), "overview/state");

        let [previous, next] = help_neighbors("course/install");
        assert_eq!(previous.id.as_str(), "course/down");
        assert_eq!(next.id.as_str(), "course/intohotpe");

        let [previous, next] = help_neighbors("cooperation/GlowPE");
        assert_eq!(previous.id.as_str(), "cooperation/PanDaPE");
        assert!(next.id.is_empty());

        let [previous, next] = help_neighbors("devdoc/API");
        assert!(previous.id.is_empty());
        assert_eq!(next.id.as_str(), "started");
        assert_eq!(next.label.as_str(), "写在前面");
    }
}
